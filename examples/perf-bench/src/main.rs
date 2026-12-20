//! Deterministic, headless Rune benchmark suite (`examples/perf-bench`).
//!
//! Run with `--profile perf` for reproducible numbers:
//!   cargo build --profile perf -p perf-bench
//!   target/perf/perf-bench [--filter <substr>] [--runs <N>] [--json] [--out <path>] [--compare <baseline.json>]

mod editor;
mod grid;
mod lists;
mod micro;
mod report;

use std::path::PathBuf;

use report::{
    BenchResult, Scorecard, build_git_rev, build_profile, load_baseline, platform_label,
    render_comparison, render_table, to_json_value,
};

#[global_allocator]
static ALLOC: procwatch::alloc::Counting = procwatch::alloc::Counting::system();

struct Cli {
    filter: Option<String>,
    runs: usize,
    json: bool,
    out: Option<PathBuf>,
    compare: Option<PathBuf>,
    list: bool,
}

type BenchFn = fn(usize) -> BenchResult;

const BENCHMARKS: &[(&str, BenchFn)] = &[
    ("static_repaint", lists::run_static_repaint),
    ("rebuild_50k_virt", lists::run_rebuild_50k_virt),
    ("rebuild_50k_eager", lists::run_rebuild_50k_eager),
    (
        "dynamic_list_churn_virt",
        lists::run_dynamic_list_churn_virt,
    ),
    ("grid_13k_virt", run_grid_virt),
    ("grid_13k_eager", run_grid_eager),
    ("resize_10k_virt", run_resize_virt),
    ("resize_10k_eager", run_resize_eager),
    ("side_spring_split", lists::run_side_spring_split),
    ("editor_typing", editor::run_editor_typing),
    ("micro_point_hit", micro::run_micro_point_hit),
    ("micro_point_hit_all", micro::run_micro_point_hit_all),
    ("micro_warm_shape", micro::run_micro_warm_shape),
    ("micro_cold_wrap", micro::run_micro_cold_wrap),
    ("micro_rewrap", micro::run_micro_rewrap),
    ("micro_caret_move", micro::run_micro_caret_move),
];

fn run_grid_virt(runs: usize) -> BenchResult {
    grid::run_grid_13k(true, runs)
}

fn run_grid_eager(runs: usize) -> BenchResult {
    grid::run_grid_13k(false, runs)
}

fn run_resize_virt(runs: usize) -> BenchResult {
    lists::run_resize_10k(true, runs)
}

fn run_resize_eager(runs: usize) -> BenchResult {
    lists::run_resize_10k(false, runs)
}

fn usage() -> &'static str {
    "Usage: perf-bench [options]\n\n\
     Options:\n  \
       --filter <substr>        Run benchmarks whose name contains <substr>\n  \
       --runs <N>               Measured iterations per benchmark (default: 11)\n  \
       --json                   Emit machine-readable JSON (schema: rune.bench.v1)\n  \
       --out <path>             Write JSON scorecard to <path>\n  \
       --compare <baseline.json> Compare results against a prior JSON file\n  \
       --list                   Print available benchmark names and exit\n  \
       -h, --help               Show this help message"
}

fn parse_args() -> Result<Cli, String> {
    let mut args = std::env::args().skip(1);
    let mut cli = Cli {
        filter: None,
        runs: 11,
        json: false,
        out: None,
        compare: None,
        list: false,
    };
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--filter" => {
                let v = args
                    .next()
                    .ok_or_else(|| "--filter requires a value".to_string())?;
                cli.filter = Some(v);
            }
            "--runs" => {
                let v = args
                    .next()
                    .ok_or_else(|| "--runs requires a positive integer".to_string())?;
                let parsed: usize = v
                    .parse()
                    .map_err(|_| format!("invalid --runs value: {v}"))?;
                if parsed == 0 {
                    return Err("--runs must be >= 1".to_string());
                }
                cli.runs = parsed;
            }
            "--json" => cli.json = true,
            "--out" => {
                let v = args
                    .next()
                    .ok_or_else(|| "--out requires a path".to_string())?;
                cli.out = Some(PathBuf::from(v));
            }
            "--compare" => {
                let v = args
                    .next()
                    .ok_or_else(|| "--compare requires a baseline JSON path".to_string())?;
                cli.compare = Some(PathBuf::from(v));
            }
            "--list" => cli.list = true,
            "-h" | "--help" => {
                println!("{}", usage());
                std::process::exit(0);
            }
            other => {
                return Err(format!("unknown argument: {other}\n\n{}", usage()));
            }
        }
    }
    Ok(cli)
}

fn main() {
    let cli = match parse_args() {
        Ok(c) => c,
        Err(msg) => {
            eprintln!("perf-bench: {msg}");
            std::process::exit(2);
        }
    };

    if cli.list {
        for (name, _) in BENCHMARKS {
            println!("{name}");
        }
        return;
    }

    if build_profile() != "perf" {
        eprintln!(
            "perf-bench: warning: running '{}' profile build; use `cargo build --profile perf -p perf-bench` for comparable numbers.",
            build_profile()
        );
    }

    let baseline = match cli.compare.as_deref() {
        Some(path) => match load_baseline(path) {
            Ok(rows) => Some(rows),
            Err(err) => {
                eprintln!("perf-bench: {err}");
                std::process::exit(2);
            }
        },
        None => None,
    };

    let selected: Vec<(&str, BenchFn)> = BENCHMARKS
        .iter()
        .copied()
        .filter(|(name, _)| cli.filter.as_deref().is_none_or(|f| name.contains(f)))
        .collect();

    if selected.is_empty() {
        eprintln!(
            "perf-bench: no benchmarks matched filter {:?}",
            cli.filter.as_deref().unwrap_or("")
        );
        std::process::exit(2);
    }

    let mut results = Vec::with_capacity(selected.len());
    for (_, func) in selected {
        results.push(func(cli.runs));
    }

    let scorecard = Scorecard {
        git_rev: build_git_rev(),
        platform: platform_label(),
        profile: build_profile(),
        results,
    };

    let json_value = to_json_value(&scorecard);
    if let Some(out_path) = cli.out.as_deref() {
        if let Some(parent) = out_path.parent().filter(|p| !p.as_os_str().is_empty()) {
            if let Err(err) = std::fs::create_dir_all(parent) {
                eprintln!("perf-bench: failed to create {}: {err}", parent.display());
                std::process::exit(1);
            }
        }
        let payload = rune_json::to_string_pretty(&json_value).expect("serialize JSON") + "\n";
        if let Err(err) = std::fs::write(out_path, payload) {
            eprintln!("perf-bench: failed to write {}: {err}", out_path.display());
            std::process::exit(1);
        }
    }

    if cli.json {
        let payload = rune_json::to_string_pretty(&json_value).expect("serialize JSON");
        println!("{payload}");
    } else if let Some(base) = baseline.as_deref() {
        print!("{}", render_comparison(&scorecard, base));
    } else {
        print!("{}", render_table(&scorecard));
    }
}
