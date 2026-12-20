#!/usr/bin/env python3
"""Exercise the real motion-audit shell scripts with stand-ins for Cargo and GPU apps."""

import os
from pathlib import Path
import shutil
import subprocess
import tempfile

HERE = Path(__file__).resolve().parent


def command(path, body):
    path.write_text("#!/bin/sh\nset -eu\n" + body)
    path.chmod(0o755)


def setup(root):
    scripts = root / "scripts/motion-audit"
    scripts.mkdir(parents=True)
    shutil.copy2(HERE / "gate", scripts)
    shutil.copytree(HERE / "scenarios", scripts / "scenarios")
    (scripts / "analyze.py").write_text("""
import sys
from pathlib import Path
assert sys.argv[-1] == "--fail"
assert sys.argv[1:-1] == Path("recordings").read_text().splitlines()
print("analyzed this run")
""")
    command(root / "cargo", """
if [ "$1" = build ]; then
  target_dir=${CARGO_TARGET_DIR:-target}
  mkdir -p "$target_dir/release/examples"
  while [ "$#" -gt 0 ]; do
    case "$1" in
      -p) cp record "$target_dir/release/$2"; shift ;;
      --example) cp record "$target_dir/release/examples/$2"; shift ;;
    esac
    shift
  done
  exit 0
fi
test "$1" = test
cells=1
case "$FAULT" in
  skip) cells=0 ;;
  missing-summary) exit 0 ;;
esac
echo "motion gate: $cells cells, 48 frames, 0 findings (0 allowed, 0 unused allow rows)" >"$MOTION_GATE_OUT"
if [ "$FAULT" = test-error ]; then exit 101; fi
""")
    command(root / "record", """
trace=${RUNE_MOTION_GATE%.gate.txt}.jsonl
echo "$trace" >> recordings
if [ "$FAULT" != missing-trace ]; then echo '{}' >"$trace"; fi
case "$FAULT" in
  missing-gate) exit 0 ;;
  finding) echo "jump witness" >"$RUNE_MOTION_GATE" ;;
  *) : >"$RUNE_MOTION_GATE" ;;
esac
""")


def check(root, fault, status, message, target_dir=None):
    (root / "recordings").write_text("")
    env = {"PATH": f"{root}:{os.environ['PATH']}", "FAULT": fault}
    if target_dir is not None:
        env["CARGO_TARGET_DIR"] = str(target_dir)
    result = subprocess.run(
        ["sh", HERE / "run.sh", root / "shared output"], cwd=root,
        env=env,
        stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True,
    )
    assert result.returncode == status and message in result.stdout, (fault, result.stdout)
    assert ("analyzed this run" in result.stdout) == (status == 0)
    return (root / "recordings").read_text().splitlines()


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        setup(root)
        out = root / "shared output"
        out.mkdir()
        (out / "stale.gate.txt").write_text("old finding")
        (out / "stale.jsonl").write_text("old trace")
        default_recordings = check(root, "clean", 0, "analyzed this run")
        assert len(default_recordings) > 0
        shutil.rmtree(root / "target")
        assert check(root, "clean", 0, "analyzed this run", target_dir=root / "build cache") == default_recordings
        shutil.rmtree(root / "build cache")
        assert check(root, "clean", 0, "analyzed this run", target_dir="relative build cache") == default_recordings
        shutil.rmtree(root / "relative build cache")
        check(root, "test-error", 101, "0 findings")
        check(root, "skip", 1, "no passing recording")
        check(root, "missing-summary", 1, "test didn't run")
        check(root, "missing-gate", 1, "missing report")
        check(root, "finding", 1, "jump witness")
        check(root, "missing-trace", 1, "missing trace")
