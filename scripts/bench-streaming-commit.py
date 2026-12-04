#!/usr/bin/env python3
"""Alternate two perf-profile streaming_commit_bench binaries; emit all runs and medians."""
import argparse
import json
import os
import statistics
import subprocess

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument("--before", required=True)
parser.add_argument("--after", required=True)
parser.add_argument("--runs", type=int, default=7)
args = parser.parse_args()
assert args.runs >= 5, "use at least five measured pairs"
results = {}
for run in range(args.runs + 1):
    for label in (["before", "after"] if run % 2 == 0 else ["after", "before"]):
        load = os.getloadavg()
        output = subprocess.check_output([getattr(args, label)], text=True)
        for line in output.splitlines():
            if not line.startswith("METRIC "):
                continue
            values = dict(part.split("=", 1) for part in line.split()[1:])
            print(json.dumps(dict(build=label, run=run, warmup=run == 0, load=load, **values)), flush=True)
            if run:
                key = (label, values["versioned"], values["hz"])
                results.setdefault(key, []).append(values)
for (label, versioned, hz), rows in sorted(results.items()):
    summary = dict(build=label, versioned=versioned, hz=hz, runs=len(rows))
    for metric in ("commit_us_p50", "commit_us_p95", "allocs", "bytes", "view_us", "layout_us", "apply_us", "commit_cpu_us"):
        values = sorted(float(row[metric]) for row in rows)
        summary[metric] = dict(median=statistics.median(values), min=values[0], max=values[-1])
    print("SUMMARY " + json.dumps(summary), flush=True)
