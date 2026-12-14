#!/usr/bin/env python3
"""Cross-platform reproducible benchmark runner for Rune (Python 3.10+ stdlib only).

Runs `examples/perf-bench` (building with `--profile perf` or reusing an existing
`--profile perf` `--binary`), optionally adds `examples/shelf-bench` metrics when
present (`--with-shelf`), and optionally collects Cargo dependency, build, and
artifact-size metrics (`--build-metrics`). Emits a single unified JSON scorecard
and Markdown summary table, with `--compare <prev.json>` diffing every row.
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
from typing import Any

from perf_binary import perf_binary

ROOT = pathlib.Path(__file__).resolve().parents[1]
SCHEMA = "rune.bench.suite.v1"
EXE_SUFFIX = ".exe" if os.name == "nt" else ""

TIME_TO_NS: dict[str, float] = {
    "ns": 1.0,
    "us": 1e3,
    "ms": 1e6,
    "s": 1e9,
}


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


def resolve_binary_path(path: pathlib.Path) -> pathlib.Path:
    """Appends `.exe` on Windows when missing and validates `--profile perf` layout."""
    candidate = path
    if os.name == "nt" and not candidate.is_file() and candidate.suffix.lower() != ".exe":
        with_exe = candidate.with_name(candidate.name + ".exe")
        if with_exe.is_file():
            candidate = with_exe
    return perf_binary(candidate)


def target_dir(root: pathlib.Path, env: dict[str, str] | None = None) -> pathlib.Path:
    src_env = env if env is not None else os.environ
    env_dir = src_env.get("CARGO_TARGET_DIR")
    if env_dir:
        return pathlib.Path(env_dir).resolve()
    return root / "target"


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


def build_perf_binary(
    root: pathlib.Path,
    package: str,
    bin_name: str | None = None,
    target: str | None = None,
    env: dict[str, str] | None = None,
) -> tuple[pathlib.Path, float]:
    """Builds `package` with `--profile perf` and resolves Cargo's exact emitted executable path."""
    cmd = ["cargo", "build", "--profile", "perf", "-p", package, "--message-format=json-render-diagnostics"]
    if bin_name:
        cmd.extend(["--bin", bin_name])
    if target:
        cmd.extend(["--target", target])
    proc, elapsed_s = run_cmd(cmd, cwd=root, env=env)
    want_name = bin_name or package
    emitted: pathlib.Path | None = None
    for line in proc.stdout.splitlines():
        line = line.strip()
        if not line.startswith("{"):
            continue
        try:
            msg = json.loads(line)
        except json.JSONDecodeError:
            continue
        if msg.get("reason") != "compiler-artifact":
            continue
        exe = msg.get("executable")
        if not exe:
            continue
        target_info = msg.get("target") or {}
        if target_info.get("name") == want_name:
            emitted = pathlib.Path(exe)
    if emitted is None:
        base = target_dir(root, env)
        emitted = (base / target / "perf" if target else base / "perf") / f"{want_name}{EXE_SUFFIX}"
    if not emitted.is_file():
        raise FileNotFoundError(f"expected built binary at {emitted}")
    return perf_binary(emitted), elapsed_s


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
    if proc.stderr.strip():
        sys.stderr.write(proc.stderr)
    data = json.loads(proc.stdout)
    if not isinstance(data, dict) or "results" not in data:
        raise RuntimeError(f"unexpected perf-bench JSON output:\n{proc.stdout[:500]}")
    profile = data.get("binaryProfile") or data.get("profile")
    if profile and profile != "perf":
        raise RuntimeError(
            f"refusing to accept non-perf binary output from {binary}: binaryProfile={profile!r}. "
            "Rebuild with `cargo build --profile perf -p perf-bench`."
        )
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


def collect_shelf_bench(root: pathlib.Path, runs: int, target: str | None = None) -> dict[str, Any]:
    shelf_dir = root / "examples" / "shelf-bench"
    if not shelf_dir.is_dir():
        return {"available": False, "reason": "examples/shelf-bench not present"}
    binary, _ = build_perf_binary(root, "shelf-bench", target=target)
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


def collect_dependency_stats(root: pathlib.Path) -> dict[str, Any]:
    """Queries `cargo metadata --locked --format-version 1` for exact dependency classification.

    Never falls back to heuristic name/dependency guesses: returns `available: false` and `null`
    counts if `cargo metadata` fails.
    """
    unavailable: dict[str, Any] = {
        "available": False,
        "status": "unavailable",
        "totalPackages": None,
        "workspacePackages": None,
        "vendoredPathCrates": None,
        "thirdPartyCrates": None,
        "procMacroCrates": None,
        "buildScriptCrates": None,
    }
    try:
        full_proc, _ = run_cmd(
            ["cargo", "metadata", "--locked", "--format-version", "1"],
            cwd=root,
            timeout=180,
        )
        meta = json.loads(full_proc.stdout)
    except (OSError, RuntimeError, json.JSONDecodeError) as exc:
        unavailable["error"] = str(exc)
        return unavailable

    ws_ids = set(meta.get("workspace_members", []))
    packages = meta.get("packages", [])
    vendored_path = 0
    third_party = 0
    proc_macro = 0
    build_script = 0

    for pkg in packages:
        if pkg.get("id") in ws_ids:
            continue
        if pkg.get("source") is None:
            vendored_path += 1
        else:
            third_party += 1
        targets = pkg.get("targets", [])
        if any("proc-macro" in t.get("kind", []) for t in targets):
            proc_macro += 1
        if any("custom-build" in t.get("kind", []) for t in targets):
            build_script += 1

    return {
        "available": True,
        "status": "ok",
        "totalPackages": len(packages),
        "workspacePackages": len(ws_ids),
        "vendoredPathCrates": vendored_path,
        "thirdPartyCrates": third_party,
        "procMacroCrates": proc_macro,
        "buildScriptCrates": build_script,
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


def try_stripped_size_bytes(binary: pathlib.Path | None) -> int | None:
    """Returns the stripped executable byte size when `strip` succeeds, else `None`."""
    if binary is None or not binary.is_file():
        return None
    if os.name == "nt":
        return None
    strip_tool = shutil.which("strip")
    if not strip_tool:
        return None
    with tempfile.TemporaryDirectory(prefix="rune-strip-") as tmp:
        copy = pathlib.Path(tmp) / binary.name
        shutil.copy2(binary, copy)
        res = subprocess.run([strip_tool, str(copy)], capture_output=True)
        if res.returncode == 0 and copy.is_file():
            return copy.stat().st_size
    return None


def collect_build_metrics(root: pathlib.Path, package: str, target: str | None = None) -> dict[str, Any]:
    dep_stats = collect_dependency_stats(root)
    with tempfile.TemporaryDirectory(prefix="rune-bench-build-") as tmp:
        tmp_target = pathlib.Path(tmp) / "target"
        env = os.environ.copy()
        env["CARGO_TARGET_DIR"] = str(tmp_target)

        debug_cmd = ["cargo", "build", "-p", package]
        if target:
            debug_cmd.extend(["--target", target])
        _, cold_debug_s = run_cmd(debug_cmd, cwd=root, env=env)
        debug_target_bytes = dir_size_bytes(tmp_target)

        perf_bin: pathlib.Path | None = None
        try:
            perf_bin, clean_perf_s = build_perf_binary(root, package, target=target, env=env)
        except FileNotFoundError:
            clean_perf_s = 0.0
            perf_bin = None

        binary_bytes = perf_bin.stat().st_size if (perf_bin and perf_bin.is_file()) else None
        stripped_bytes = try_stripped_size_bytes(perf_bin)
        total_target_bytes = dir_size_bytes(tmp_target)

    return {
        "package": package,
        "dependencies": dep_stats,
        "coldDebugBuildSeconds": round(cold_debug_s, 3),
        "cleanPerfBuildSeconds": round(clean_perf_s, 3) if perf_bin is not None else None,
        "binaryBytes": binary_bytes,
        "strippedBinaryBytes": stripped_bytes,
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


def format_value(value: float | None, unit: str) -> str:
    if value is None:
        return "n/a"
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


def to_ns(value: float, unit: str) -> float | None:
    scale = TIME_TO_NS.get(unit)
    return value * scale if scale is not None else None


def unified_rows(scorecard: dict[str, Any]) -> list[dict[str, Any]]:
    rows: list[dict[str, Any]] = []
    perf = scorecard.get("perfBench") or {}
    for r in perf.get("results", []):
        unit = r.get("unit", "ms")
        median = float(r.get("median", 0.0))
        median_ns = float(r["medianNs"]) if "medianNs" in r else (to_ns(median, unit) or 0.0)
        p95 = float(r.get("p95", 0.0))
        rows.append(
            {
                "name": r["name"],
                "unit": unit,
                "value": median,
                "medianNs": median_ns,
                "p95": p95,
                "allocs": float(r.get("allocs", 0.0)),
                "allocBytes": float(r.get("allocBytes", 0.0)),
                "heapLiveBytes": int(r.get("heapLiveBytes", 0)),
            }
        )
    shelf = scorecard.get("shelfBench") or {}
    for r in shelf.get("results", []):
        unit = r.get("unit", "ms")
        median = float(r.get("median", 0.0))
        row: dict[str, Any] = {
            "name": r["name"],
            "unit": unit,
            "value": median,
        }
        ns_val = to_ns(median, unit)
        if ns_val is not None:
            row["medianNs"] = ns_val
        rows.append(row)
    bm = scorecard.get("buildMetrics")
    if isinstance(bm, dict):
        deps = bm.get("dependencies") or bm.get("cargoLock") or {}
        extras = [
            ("build_third_party_crates", "count", deps.get("thirdPartyCrates")),
            ("build_vendored_path_crates", "count", deps.get("vendoredPathCrates")),
            ("build_proc_macro_crates", "count", deps.get("procMacroCrates")),
            ("build_script_crates", "count", deps.get("buildScriptCrates")),
            ("build_cold_debug_s", "s", bm.get("coldDebugBuildSeconds")),
            ("build_clean_perf_s", "s", bm.get("cleanPerfBuildSeconds")),
            ("build_binary_bytes", "bytes", bm.get("binaryBytes")),
            ("build_stripped_binary_bytes", "bytes", bm.get("strippedBinaryBytes")),
            ("build_target_bytes", "bytes", bm.get("totalTargetBytes")),
        ]
        for name, unit, val in extras:
            row = {
                "name": name,
                "unit": unit,
                "value": float(val) if val is not None else None,
            }
            if val is not None:
                ns_val = to_ns(float(val), unit)
                if ns_val is not None:
                    row["medianNs"] = ns_val
            rows.append(row)
    return rows


def format_diff_col(b: dict[str, Any], r: dict[str, Any]) -> str:
    b_val = b.get("value")
    c_val = r.get("value")
    if b_val is None or c_val is None:
        return "n/a"
    b_unit = b.get("unit") or ""
    c_unit = r.get("unit") or ""
    b_ns = b.get("medianNs") if "medianNs" in b else to_ns(float(b_val), b_unit)
    c_ns = r.get("medianNs") if "medianNs" in r else to_ns(float(c_val), c_unit)
    if b_ns is not None and c_ns is not None:
        return f"{b_ns / c_ns:.2f}x" if c_ns > 0 else "n/a"
    if b_unit == "bytes" and c_unit == "bytes":
        pct = ((float(c_val) - float(b_val)) / float(b_val) * 100.0) if float(b_val) > 0 else 0.0
        return f"{format_delta_bytes(float(c_val) - float(b_val))} ({pct:+.1f}%)"
    if b_unit == "MiB" and c_unit == "MiB":
        delta = float(c_val) - float(b_val)
        pct = (delta / float(b_val) * 100.0) if float(b_val) > 0 else 0.0
        return f"{delta:+.2f} MiB ({pct:+.1f}%)"
    if b_unit == "count" and c_unit == "count":
        delta = float(c_val) - float(b_val)
        return f"{delta:+.0f}"
    delta = float(c_val) - float(b_val)
    return f"{delta:+.2f} {c_unit}".strip()


def render_markdown(scorecard: dict[str, Any], baseline: dict[str, Any] | None = None) -> str:
    bin_rev = scorecard.get("binaryRev") or scorecard.get("gitRev", "unknown")
    bin_profile = scorecard.get("binaryProfile", "unknown")
    header = (
        f"### Rune Benchmark Scorecard (`{scorecard.get('platform', 'unknown')}`, "
        f"binary rev `{bin_rev}`, profile `{bin_profile}`)\n"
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
        diff_col = format_diff_col(b, r)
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
            f"| `{r['name']}` | {format_value(b['value'], b['unit'])} | {format_value(r['value'], r['unit'])} | "
            f"{diff_col} | {alloc_col} | {heap_col} |"
        )
    return "\n".join(lines) + "\n"


def parse_args(argv: list[str] | None = None) -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        description="Run Rune perf-bench and optional shelf-bench / build metrics (Python 3.10+).",
    )
    parser.add_argument(
        "--binary",
        type=pathlib.Path,
        default=None,
        help="Path to an existing `--profile perf` perf-bench binary (skips cargo build).",
    )
    parser.add_argument(
        "--target",
        default=None,
        help="Optional Cargo `--target <triple>` for building perf-bench / build-metrics.",
    )
    parser.add_argument(
        "--filter",
        default=None,
        help="Forward `--filter <substr>` to perf-bench.",
    )
    parser.add_argument(
        "--runs",
        type=int,
        default=11,
        help="Measured iterations per benchmark passed to perf-bench (default: 11).",
    )
    parser.add_argument(
        "--with-shelf",
        action="store_true",
        help="Also run examples/shelf-bench probes when examples/shelf-bench is present.",
    )
    parser.add_argument(
        "--build-metrics",
        action="store_true",
        help="Also measure cargo metadata dependency counts, cold debug / clean perf build times, binary size, and target/ size.",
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


def _configure_stdio_utf8() -> None:
    for stream in (sys.stdout, sys.stderr):
        reconfigure = getattr(stream, "reconfigure", None)
        if callable(reconfigure):
            try:
                reconfigure(encoding="utf-8", errors="replace")
            except (OSError, ValueError):
                pass


def main(argv: list[str] | None = None) -> int:
    _configure_stdio_utf8()
    args = parse_args(argv)

    baseline: dict[str, Any] | None = None
    if args.compare is not None:
        raw_base = json.loads(args.compare.read_text(encoding="utf-8"))
        baseline = normalize_baseline(raw_base)

    if args.binary is not None:
        binary = resolve_binary_path(args.binary)
    else:
        binary, _ = build_perf_binary(ROOT, "perf-bench", target=args.target)

    perf_data = run_perf_bench(binary, runs=args.runs, filt=args.filter)
    binary_rev = perf_data.get("binaryRev") or perf_data.get("gitRev") or "unknown"
    binary_profile = perf_data.get("binaryProfile") or perf_data.get("profile") or "unknown"

    scorecard: dict[str, Any] = {
        "schema": SCHEMA,
        "timestampUtc": dt.datetime.now(dt.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
        "checkoutGitRev": git_rev(ROOT),
        "binaryRev": binary_rev,
        "binaryProfile": binary_profile,
        "binaryPath": str(binary),
        "platform": platform_label(),
        "perfBench": perf_data,
    }

    if args.with_shelf:
        scorecard["shelfBench"] = collect_shelf_bench(ROOT, runs=args.runs, target=args.target)

    if args.build_metrics:
        scorecard["buildMetrics"] = collect_build_metrics(ROOT, args.build_package, target=args.target)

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