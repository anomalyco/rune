#!/usr/bin/env python3
"""Cross-platform reproducible benchmark runner for Rune.

Runs `examples/perf-bench` (building with `--profile perf` or reusing an existing
`--binary`), optionally adds `examples/shelf-bench` metrics when present
(`--with-shelf`), and optionally collects Cargo dependency / build / artifact
size metrics (`--build-metrics`). Emits a single unified JSON scorecard and
Markdown summary table, with `--compare <prev.json>` diffing every row.

Python 3 standard library only (macOS, Windows, Linux).
"""

from __future__ import annotations

import argparse
import datetime as dt
import json
import os
import pathlib
import platform
import re
import shutil
import statistics
import subprocess
import sys
import tempfile
import time
import tomllib
from typing import Any

ROOT = pathlib.Path(__file__).resolve().parents[1]
SCHEMA = "rune.bench.suite.v1"
EXE_SUFFIX = ".exe" if os.name == "nt" else ""


def git_rev(root: pathlib.Path) -> str:
    try:
        out = subprocess.check_output(
            ["git", "rev-parse", "--short=12", "HEAD"],
            cwd=root,
            stderr=subprocess.DEVNULL,
            text=True,
        ).strip()
        return out or "unknown"
    except (OSError, subprocess.CalledProcessError):
        return "unknown"


def platform_label() -> str:
    sys_name = platform.system().lower()
    machine = platform.machine().lower()
    return f"{sys_name}-{machine}"


def target_dir(root: pathlib.Path) -> pathlib.Path:
    env_dir = os.environ.get("CARGO_TARGET_DIR")
    if env_dir:
        return pathlib.Path(env_dir).resolve()
    return root / "target"


def perf_binary_path(root: pathlib.Path, name: str) -> pathlib.Path:
    return target_dir(root) / "perf" / f"{name}{EXE_SUFFIX}"


def run_cmd(
    cmd: list[str],
    *,
    cwd: pathlib.Path = ROOT,
    env: dict[str, str] | None = None,
    timeout: int = 1800,
) -> tuple[subprocess.CompletedProcess[str], float]:
    t0 = time.perf_counter()
    proc = subprocess.run(
        cmd,
        cwd=cwd,
        env=env,
        capture_output=True,
        text=True,
        timeout=timeout,
    )
    elapsed_s = time.perf_counter() - t0
    if proc.returncode != 0:
        detail = (proc.stdout + "\n" + proc.stderr).strip()
        raise RuntimeError(f"command failed ({proc.returncode}): {' '.join(cmd)}\n{detail}")
    return proc, elapsed_s


def build_perf_binary(root: pathlib.Path, package: str, bin_name: str | None = None) -> pathlib.Path:
    cmd = ["cargo", "build", "--profile", "perf", "-p", package]
    if bin_name:
        cmd.extend(["--bin", bin_name])
    run_cmd(cmd, cwd=root)
    path = perf_binary_path(root, bin_name or package)
    if not path.is_file():
        raise FileNotFoundError(f"expected built binary at {path}")
    return path


def run_perf_bench(
    binary: pathlib.Path,
    *,
    runs: int,
    filt: str | None,
) -> dict[str, Any]:
    cmd = [str(binary), "--runs", str(runs), "--json"]
    if filt:
        cmd.extend(["--filter", filt])
    proc, _ = run_cmd(cmd, cwd=ROOT)
    data = json.loads(proc.stdout)
    if not isinstance(data, dict) or "results" not in data:
        raise RuntimeError(f"unexpected perf-bench JSON output:\n{proc.stdout[:500]}")
    return data


def _extract_number(text: str, patterns: list[str]) -> float | None:
    for pat in patterns:
        m = re.search(pat, text, flags=re.IGNORECASE)
        if m:
            try:
                return float(m.group(1))
            except ValueError:
                continue
    return None


def _run_shelf_probe(binary: pathlib.Path, flag: str, runs: int) -> dict[str, Any] | None:
    """Runs one optional shelf-bench probe mode and extracts its primary metric."""
    samples: list[float] = []
    extra_keys: dict[str, list[float]] = {}
    for i in range(runs + 1):
        proc = subprocess.run(
            [str(binary), flag],
            cwd=ROOT,
            capture_output=True,
            text=True,
            timeout=120,
        )
        if proc.returncode != 0:
            return None
        combined = proc.stdout + "\n" + proc.stderr
        parsed_json: dict[str, Any] | None = None
        for line in reversed(proc.stdout.splitlines()):
            line = line.strip()
            if line.startswith("{") and line.endswith("}"):
                try:
                    parsed_json = json.loads(line)
                    break
                except json.JSONDecodeError:
                    pass
        if parsed_json:
            if i == 0:
                continue
            for k, v in parsed_json.items():
                if isinstance(v, (int, float)):
                    extra_keys.setdefault(k, []).append(float(v))
            primary = _extract_number(
                json.dumps(parsed_json),
                [
                    r'"(?:p50_ms|median_ms|first_pixels_ms|process_ms|rss_mb|footprint_mb|ram_mb)"\s*:\s*([\d.]+)',
                ],
            )
            if primary is not None:
                samples.append(primary)
        else:
            val = _extract_number(
                combined,
                [
                    r"p50[=:\s]+([\d.]+)\s*ms",
                    r"median[=:\s]+([\d.]+)\s*ms",
                    r"first[_ -]pixels[=:\s]+([\d.]+)\s*ms",
                    r"(?:idle[_ -]?ram|rss|footprint)[=:\s]+([\d.]+)\s*(?:mb|mib)",
                    r"([\d.]+)\s*ms",
                ],
            )
            if val is not None and i > 0:
                samples.append(val)
    if not samples and not extra_keys:
        return None
    out: dict[str, Any] = {}
    if samples:
        out["median"] = statistics.median(samples)
        out["samples"] = samples
    if extra_keys:
        out["fields"] = {k: statistics.median(v) for k, v in extra_keys.items()}
    return out


def collect_shelf_bench(root: pathlib.Path, runs: int) -> dict[str, Any]:
    shelf_dir = root / "examples" / "shelf-bench"
    if not shelf_dir.is_dir():
        return {"available": False, "reason": "examples/shelf-bench not present"}
    binary = build_perf_binary(root, "shelf-bench")
    probes = [
        ("shelf_first_pixels", "--first-pixels", "ms"),
        ("shelf_idle_ram", "--idle-ram", "MiB"),
        ("shelf_scroll_bench", "--scroll-bench", "ms"),
        ("shelf_static_repaint", "--static-repaint", "ms"),
    ]
    rows: list[dict[str, Any]] = []
    for name, flag, unit in probes:
        res = _run_shelf_probe(binary, flag, runs=max(1, min(runs, 5)))
        if res is None:
            continue
        row: dict[str, Any] = {
            "name": name,
            "category": "shelf",
            "unit": unit,
            "median": res.get("median", 0.0),
        }
        if "fields" in res:
            row["fields"] = res["fields"]
        rows.append(row)
    return {"available": True, "binary": str(binary), "results": rows}


def parse_cargo_lock_stats(root: pathlib.Path) -> dict[str, int]:
    lock_path = root / "Cargo.lock"
    if not lock_path.is_file():
        return {
            "totalPackages": 0,
            "workspacePackages": 0,
            "thirdPartyCrates": 0,
            "procMacroCrates": 0,
            "buildScriptCrates": 0,
        }
    with lock_path.open("rb") as fh:
        lock_data = tomllib.load(fh)
    packages = lock_data.get("package", [])
    total = len(packages)
    workspace_count = 0
    third_party = 0
    proc_macro_names: set[str] = set()
    build_script_names: set[str] = set()

    for pkg in packages:
        source = pkg.get("source")
        if source is None:
            workspace_count += 1
        else:
            third_party += 1
        name = pkg.get("name", "")
        deps = pkg.get("dependencies", [])
        dep_names = {d.split()[0] for d in deps}
        if "proc-macro2" in dep_names or "syn" in dep_names or name.endswith("-derive") or name.endswith("-macros") or name.endswith("-macro"):
            if source is not None:
                proc_macro_names.add(name)
        if any(d in dep_names for d in ("cc", "bindgen", "pkg-config", "cmake", "autocfg", "rustc_version", "version_check")):
            if source is not None:
                build_script_names.add(name)

    # Enrich with exact cargo metadata when available (still zero compilation).
    try:
        proc, _ = run_cmd(["cargo", "metadata", "--format-version", "1"], cwd=root, timeout=180)
        meta = json.loads(proc.stdout)
        ws_ids = set(meta.get("workspace_members", []))
        exact_proc = 0
        exact_build = 0
        exact_third = 0
        for pkg in meta.get("packages", []):
            if pkg.get("id") in ws_ids:
                continue
            exact_third += 1
            targets = pkg.get("targets", [])
            if any("proc-macro" in t.get("kind", []) for t in targets):
                exact_proc += 1
            if any("custom-build" in t.get("kind", []) for t in targets):
                exact_build += 1
        return {
            "totalPackages": total,
            "workspacePackages": len(ws_ids),
            "thirdPartyCrates": exact_third,
            "procMacroCrates": exact_proc,
            "buildScriptCrates": exact_build,
        }
    except (OSError, RuntimeError, json.JSONDecodeError):
        return {
            "totalPackages": total,
            "workspacePackages": workspace_count,
            "thirdPartyCrates": third_party,
            "procMacroCrates": len(proc_macro_names),
            "buildScriptCrates": len(build_script_names),
        }


def dir_size_bytes(path: pathlib.Path) -> int:
    total = 0
    if not path.exists():
        return 0
    for entry_root, _, files in os.walk(path):
        for fname in files:
            fpath = pathlib.Path(entry_root) / fname
            try:
                if not fpath.is_symlink():
                    total += fpath.stat().st_size
            except OSError:
                continue
    return total


def stripped_size_bytes(binary: pathlib.Path) -> int:
    if not binary.is_file():
        return 0
    strip_tool = shutil.which("strip")
    if not strip_tool or os.name == "nt":
        return binary.stat().st_size
    with tempfile.TemporaryDirectory(prefix="rune-strip-") as tmp:
        copy = pathlib.Path(tmp) / binary.name
        shutil.copy2(binary, copy)
        res = subprocess.run([strip_tool, str(copy)], capture_output=True)
        if res.returncode == 0 and copy.is_file():
            return copy.stat().st_size
    return binary.stat().st_size


def collect_build_metrics(root: pathlib.Path, package: str) -> dict[str, Any]:
    lock_stats = parse_cargo_lock_stats(root)
    with tempfile.TemporaryDirectory(prefix="rune-bench-build-") as tmp:
        tmp_target = pathlib.Path(tmp) / "target"
        env = os.environ.copy()
        env["CARGO_TARGET_DIR"] = str(tmp_target)

        _, cold_debug_s = run_cmd(
            ["cargo", "build", "-p", package],
            cwd=root,
            env=env,
        )
        debug_target_bytes = dir_size_bytes(tmp_target)

        _, clean_perf_s = run_cmd(
            ["cargo", "build", "--profile", "perf", "-p", package],
            cwd=root,
            env=env,
        )
        perf_bin = tmp_target / "perf" / f"{package}{EXE_SUFFIX}"
        raw_bin_bytes = perf_bin.stat().st_size if perf_bin.is_file() else 0
        strip_bin_bytes = stripped_size_bytes(perf_bin)
        total_target_bytes = dir_size_bytes(tmp_target)

    return {
        "package": package,
        "cargoLock": lock_stats,
        "coldDebugBuildSeconds": round(cold_debug_s, 3),
        "cleanPerfBuildSeconds": round(clean_perf_s, 3),
        "perfBinaryBytes": raw_bin_bytes,
        "strippedBinaryBytes": strip_bin_bytes,
        "debugTargetBytes": debug_target_bytes,
        "totalTargetBytes": total_target_bytes,
    }


def format_bytes(num: float) -> str:
    abs_n = abs(num)
    if abs_n >= 1024.0 * 1024.0 * 1024.0:
        return f"{num / (1024.0 ** 3):.2f} GiB"
    if abs_n >= 1024.0 * 1024.0:
        return f"{num / (1024.0 ** 2):.2f} MiB"
    if abs_n >= 1024.0:
        return f"{num / 1024.0:.1f} KiB"
    return f"{num:.0f} B"


def format_delta_bytes(delta: float) -> str:
    if abs(delta) < 0.5:
        return "0 B"
    sign = "+" if delta > 0 else "-"
    return f"{sign}{format_bytes(abs(delta))}"


def format_value(value: float, unit: str) -> str:
    if unit == "ms":
        return f"{value:.3f} ms"
    if unit == "us":
        return f"{value:.2f} µs"
    if unit == "ns":
        return f"{value:.1f} ns"
    if unit == "s":
        return f"{value:.2f} s"
    if unit == "bytes":
        return format_bytes(value)
    if unit == "MiB":
        return f"{value:.2f} MiB"
    if unit == "count":
        return f"{int(round(value))}"
    return f"{value:.3f} {unit}".strip()


def unified_rows(scorecard: dict[str, Any]) -> list[dict[str, Any]]:
    rows: list[dict[str, Any]] = []
    perf = scorecard.get("perfBench") or {}
    for r in perf.get("results", []):
        rows.append(
            {
                "name": r["name"],
                "unit": r.get("unit", "ms"),
                "value": float(r.get("median", 0.0)),
                "p95": float(r.get("p95", 0.0)),
                "allocs": float(r.get("allocs", 0.0)),
                "allocBytes": float(r.get("allocBytes", 0.0)),
                "heapLiveBytes": int(r.get("heapLiveBytes", 0)),
                "lowerIsBetter": True,
            }
        )
    shelf = scorecard.get("shelfBench") or {}
    for r in shelf.get("results", []):
        rows.append(
            {
                "name": r["name"],
                "unit": r.get("unit", "ms"),
                "value": float(r.get("median", 0.0)),
                "lowerIsBetter": True,
            }
        )
    bm = scorecard.get("buildMetrics")
    if isinstance(bm, dict):
        lock = bm.get("cargoLock", {})
        extras = [
            ("build_third_party_crates", "count", lock.get("thirdPartyCrates")),
            ("build_proc_macro_crates", "count", lock.get("procMacroCrates")),
            ("build_script_crates", "count", lock.get("buildScriptCrates")),
            ("build_cold_debug_s", "s", bm.get("coldDebugBuildSeconds")),
            ("build_clean_perf_s", "s", bm.get("cleanPerfBuildSeconds")),
            ("build_stripped_binary_bytes", "bytes", bm.get("strippedBinaryBytes")),
            ("build_target_bytes", "bytes", bm.get("totalTargetBytes")),
        ]
        for name, unit, val in extras:
            if val is not None:
                rows.append(
                    {
                        "name": name,
                        "unit": unit,
                        "value": float(val),
                        "lowerIsBetter": True,
                    }
                )
    return rows


def render_markdown(scorecard: dict[str, Any], baseline: dict[str, Any] | None = None) -> str:
    header = (
        f"### Rune Benchmark Scorecard (`{scorecard.get('platform', 'unknown')}`, "
        f"rev `{scorecard.get('gitRev', 'unknown')}`)\n"
    )
    rows = unified_rows(scorecard)
    if baseline is None:
        lines = [
            header,
            "| Metric | Median | p95 | Allocs/op | Alloc bytes/op | Live heap |",
            "| --- | ---: | ---: | ---: | ---: | ---: |",
        ]
        for r in rows:
            p95 = format_value(r["p95"], r["unit"]) if "p95" in r else "—"
            allocs = f"{r['allocs']:.1f}" if "allocs" in r else "—"
            abytes = format_bytes(r["allocBytes"]) if "allocBytes" in r else "—"
            heap = format_bytes(float(r["heapLiveBytes"])) if "heapLiveBytes" in r else "—"
            lines.append(
                f"| `{r['name']}` | {format_value(r['value'], r['unit'])} | {p95} | {allocs} | {abytes} | {heap} |"
            )
        return "\n".join(lines) + "\n"

    base_map = {r["name"]: r for r in unified_rows(baseline)}
    lines = [
        header,
        "| Metric | Baseline | Candidate | Speedup / Δ | Alloc Δ | Heap Δ |",
        "| --- | ---: | ---: | ---: | ---: | ---: |",
    ]
    for r in rows:
        b = base_map.get(r["name"])
        if b is None:
            lines.append(
                f"| `{r['name']}` | — | {format_value(r['value'], r['unit'])} | new | — | — |"
            )
            continue
        unit = b.get("unit") or r["unit"]
        b_val = float(b["value"])
        c_val = float(r["value"])
        if unit in ("ms", "us", "ns", "s"):
            diff_col = f"{b_val / c_val:.2f}x" if c_val > 0 else "n/a"
        elif unit == "bytes":
            pct = ((c_val - b_val) / b_val * 100.0) if b_val > 0 else 0.0
            diff_col = f"{format_delta_bytes(c_val - b_val)} ({pct:+.1f}%)"
        else:
            delta = c_val - b_val
            diff_col = f"{delta:+.0f}"
        if "allocs" in r and "allocs" in b:
            alloc_col = (
                f"{r['allocs'] - b['allocs']:+.1f} "
                f"({format_delta_bytes(r.get('allocBytes', 0.0) - b.get('allocBytes', 0.0))})"
            )
        else:
            alloc_col = "—"
        if "heapLiveBytes" in r and "heapLiveBytes" in b:
            heap_col = format_delta_bytes(float(r["heapLiveBytes"] - b["heapLiveBytes"]))
        else:
            heap_col = "—"
        lines.append(
            f"| `{r['name']}` | {format_value(b_val, unit)} | {format_value(c_val, unit)} | "
            f"{diff_col} | {alloc_col} | {heap_col} |"
        )
    return "\n".join(lines) + "\n"


def parse_args(argv: list[str] | None = None) -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        description="Run Rune perf-bench and optional shelf-bench / build metrics.",
    )
    parser.add_argument(
        "--binary",
        type=pathlib.Path,
        default=None,
        help="Path to an existing perf-bench binary (skips `cargo build --profile perf -p perf-bench`).",
    )
    parser.add_argument(
        "--filter",
        default=None,
        help="Forward `--filter <substr>` to perf-bench.",
    )
    parser.add_argument(
        "--runs",
        type=int,
        default=15,
        help="Measured iterations per benchmark passed to perf-bench (default: 15).",
    )
    parser.add_argument(
        "--with-shelf",
        action="store_true",
        help="Also run examples/shelf-bench probes when examples/shelf-bench is present.",
    )
    parser.add_argument(
        "--build-metrics",
        action="store_true",
        help="Also measure Cargo.lock crate counts, cold debug / clean perf build times, binary size, and target/ size.",
    )
    parser.add_argument(
        "--build-package",
        default="perf-bench",
        help="Workspace package to time for --build-metrics (default: perf-bench).",
    )
    parser.add_argument(
        "--out",
        type=pathlib.Path,
        default=None,
        help="Write the unified JSON scorecard to this path.",
    )
    parser.add_argument(
        "--markdown-out",
        type=pathlib.Path,
        default=None,
        help="Write the Markdown summary table to this path.",
    )
    parser.add_argument(
        "--compare",
        type=pathlib.Path,
        default=None,
        help="Compare against a previous bench-suite.py JSON scorecard (or perf-bench JSON).",
    )
    parser.add_argument(
        "--json",
        action="store_true",
        help="Print the unified JSON scorecard to stdout instead of the Markdown table.",
    )
    args = parser.parse_args(argv)
    if args.runs < 1:
        parser.error("--runs must be >= 1")
    return args


def normalize_baseline(raw: dict[str, Any]) -> dict[str, Any]:
    if raw.get("schema") == "rune.bench.v1" and "results" in raw:
        return {"perfBench": raw}
    return raw


def main(argv: list[str] | None = None) -> int:
    args = parse_args(argv)

    baseline: dict[str, Any] | None = None
    if args.compare is not None:
        raw_base = json.loads(args.compare.read_text(encoding="utf-8"))
        baseline = normalize_baseline(raw_base)

    binary = args.binary.resolve() if args.binary else build_perf_binary(ROOT, "perf-bench")
    if not binary.is_file():
        print(f"bench-suite: perf-bench binary not found: {binary}", file=sys.stderr)
        return 2

    perf_data = run_perf_bench(binary, runs=args.runs, filt=args.filter)
    scorecard: dict[str, Any] = {
        "schema": SCHEMA,
        "timestampUtc": dt.datetime.now(dt.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
        "gitRev": git_rev(ROOT),
        "platform": platform_label(),
        "perfBench": perf_data,
    }

    if args.with_shelf:
        scorecard["shelfBench"] = collect_shelf_bench(ROOT, runs=args.runs)

    if args.build_metrics:
        scorecard["buildMetrics"] = collect_build_metrics(ROOT, args.build_package)

    json_text = json.dumps(scorecard, indent=2) + "\n"
    if args.out is not None:
        args.out.parent.mkdir(parents=True, exist_ok=True)
        args.out.write_text(json_text, encoding="utf-8")

    md_text = render_markdown(scorecard, baseline=baseline)
    if args.markdown_out is not None:
        args.markdown_out.parent.mkdir(parents=True, exist_ok=True)
        args.markdown_out.write_text(md_text, encoding="utf-8")

    if args.json:
        sys.stdout.write(json_text)
    else:
        sys.stdout.write(md_text)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())