#!/bin/sh
# Records a motion trace of every element (--trace-all) for each scenario below, at 120 fps on
# the virtual clock, plus the final element tree and what rune::motion_gate finds (<name>.gate.txt).
# Then scripts/motion-audit/analyze.py reads them.
# Run from the repo root: scripts/motion-audit/run.sh [out-dir] (default target/motion-audit).
set -e
O="${1:-target/motion-audit}"
mkdir -p "$O"
# Absolute: the gate scenarios run inside `cargo test`, whose working directory is the package's.
O="$(CDPATH= cd -P -- "$O" && pwd)"
# Test scenarios write a summary even on success and exit nonzero for
# findings. A filter that matched no recording is not a passing scenario.
scenario() {
  report="$O/$1.gate.txt"
  MOTION_GATE_OUT="$report" sh "scripts/motion-audit/scenarios/$1.sh"
  if ! grep -Eq '^motion gate: [1-9][0-9]* cells, [1-9][0-9]* frames, 0 findings ' "$report"; then
    echo "motion gate: no passing recording in $report" >&2
    exit 1
  fi
}

scenario live-tail
scenario rising-launch
scenario launch-caret
scenario matched-crop
scenario matched-offset
scenario matched-rotation
scenario essential-loops
scenario zero-reveal
cargo build --release -p todo -p settings -p kit-gallery -p odometer -p matched -p playground
cargo build --release -p rune-kit --features rune/tooling,shell-layout --example shell --example tab_strip
cargo build --release -p rune --features tooling --example growth_reorder --example keep_stuck --example sticky --example scroll_keys --example scroll_anchor --example text_glide --example one_snap --example matched_zoom --example hold_layout
B="${CARGO_TARGET_DIR:-target}/release"
SH="$B/examples/shell"
GR="$B/examples/growth_reorder"
KS="$B/examples/keep_stuck"
S=scripts/motion-audit/scenarios
FPS=120

gate_failed=0
recordings=
# name | seconds | command (trace args appended)
run() {
  name="$1"; secs="$2"; shift 2
  frames=$(python3 -c "print(int($secs * $FPS))")
  echo "== $name ($frames frames)"
  # Headless reports contain findings only. Check this recording, since
  # the directory also holds test summaries and may contain older runs.
  gate="$O/$name.gate.txt"
  trace="$O/$name.jsonl"
  rm -f "$gate" "$trace"
  RUNE_MOTION_GATE="$gate" "$@" --fps "$FPS" --frames "$frames" --trace-all --trace "$trace" --tree "$O/$name-end.json"
  if [ ! -s "$trace" ]; then
    echo "motion gate: missing trace $trace" >&2
    gate_failed=1
  fi
  recordings="$recordings $name"
  if [ ! -f "$gate" ]; then
    echo "motion gate: missing report $gate" >&2
    gate_failed=1
  elif [ -s "$gate" ]; then
    echo "motion_gate findings in $gate:" >&2
    cat "$gate" >&2
    gate_failed=1
  fi
}

run todo-add-remove   4.4 "$B/todo" --script "$S/todo-add-remove.json"
run settings-toggle-retarget 1.5 "$B/settings" --script examples/settings/scripts/toggle-retarget.json
run settings-segmented-retarget 1.5 "$B/settings" --script examples/settings/scripts/segmented-retarget.json
run settings-slider   3.0 "$B/settings" --script examples/settings/scripts/slider.json
run settings-hover    3.0 "$B/settings" --script examples/settings/scripts/hover.json
run gallery-combobox  3.0 "$B/kit-gallery" --scene rune-combobox--searchable --script examples/kit-gallery/scripts/combobox.json
run gallery-combobox-animated 3.0 "$B/kit-gallery" --scene rune-combobox--animated-filter --script examples/kit-gallery/scripts/combobox-animated-filter.json
run gallery-scroll-bar 4.0 "$B/kit-gallery" --scene rune-scroll-bar--basic --script "$S/gallery-scroll-bar.json"
run gallery-scroll-bar-hover 3.2 "$B/kit-gallery" --scene rune-scroll-bar--basic --script "$S/gallery-scroll-bar-hover.json"
run gallery-menu-submenu 2.0 "$B/kit-gallery" --scene ui-menu--with-submenu --script "$S/gallery-menu-submenu.json"
run gallery-scroll-bar-grow 2.4 "$B/kit-gallery" --scene rune-scroll-bar--grow --scroll-bars always --script "$S/gallery-scroll-bar-grow.json"
run gallery-modal     5.5 "$B/kit-gallery" --scene motion-focus-modal --script examples/kit-gallery/scripts/motion-focus-modal.json
run gallery-stagger-list 3.0 "$B/kit-gallery" --scene motion-stagger-list --script examples/kit-gallery/scripts/motion-stagger-list.json
run gallery-mermaid-stream 4.5 "$B/kit-gallery" --scene rune-markdown--mermaid-streaming --size 1100x1400 --script "$S/gallery-mermaid-stream.json"
run gallery-spinner   2.0 "$B/kit-gallery" --scene components-spinner--sizes
run gallery-loader    2.0 "$B/kit-gallery" --scene ui-loader--sizes
run gallery-markdown-stream-tail 3.0 "$B/kit-gallery" --scene rune-markdown--stream-tail --script "$S/gallery-markdown-stream-tail.json"
run odometer          5.4 "$B/odometer" --script "$S/odometer.json"
run shell-idle        2.0 "$SH"
run shell-toggle      3.0 "$SH" --script "$S/shell-toggle.json"
run shell-peek        5.0 "$SH" --script "$S/shell-peek.json"
run shell-resize      3.6 "$SH" --script "$S/shell-resize.json"
run shell-reorder     3.6 "$SH" --script "$S/shell-reorder.json"
run shell-virtual-peek 5.0 "$SH" virtual --script "$S/shell-peek.json"
run shell-virtual-reorder 3.6 "$SH" virtual --script "$S/shell-reorder-virtual.json"
run shell-window-resize 3.0 "$SH" --script "$S/shell-window-resize.json"
run shell-virtual-window-resize 3.0 "$SH" virtual --script "$S/shell-window-resize.json"
run tab-strip       9.0 "$B/examples/tab_strip" --script "$S/tab-strip.json"
run growth-reorder    4.2 "$GR" --script "$S/growth-reorder.json"
run growth-reorder-virtual 4.0 "$GR" virtual --script "$S/growth-reorder-virtual.json"
run keep-stuck        3.2 "$KS" --script "$S/keep-stuck.json"
run growth-reorder-grow 3.5 "$GR" steer --script "$S/growth-reorder-grow.json"
run growth-reorder-gap 4.7 "$GR" steer --script "$S/growth-reorder-gap.json"
run growth-reorder-flight 2.6 "$GR" steer --script "$S/growth-reorder-flight.json"
run sticky-scroll     1.6 "$B/examples/sticky" --script crates/rune/examples/sticky.json
run scroll-keys       3.2 "$B/examples/scroll_keys" --script "$S/scroll-keys.json"
run wheel-distance    1.2 "$B/examples/scroll_keys" --script "$S/wheel-distance.json"
run scroll-anchor     3.4 "$B/examples/scroll_anchor" --script "$S/scroll-anchor.json"
run text-glide        3.8 "$B/examples/text_glide" --script "$S/text-glide.json"
run one-snap          4.4 "$B/examples/one_snap" --script "$S/one-snap.json"
run matched-zoom      3.0 "$B/examples/matched_zoom" --script "$S/matched-zoom.json"
run matched-timed     3.4 "$B/matched" --scene timed --script "$S/matched-timed.json"
run matched-in-place  4.2 "$B/matched" --scene in-place --script "$S/matched-in-place.json"
run playground-hover-press 3.0 "$B/playground" --size 960x560 --playground "Controls/Buttons/Hover & press" --script "$S/playground-hover-press.json"
run playground-loops-press 4.6 "$B/playground" --size 960x560 --playground "Controls/Motion/Loops & press offset" --script "$S/playground-loops-press.json"
run playground-live-tail 1.2 "$B/playground" --size 1100x560 --playground "Lists/Live tail growth"
run hold-layout       3.5 "$B/examples/hold_layout" --script "$S/hold-layout.json"
ls "$O"
if [ "$gate_failed" -ne 0 ]; then
  exit 1
fi

# Scenario names are single words; the output directory may contain spaces.
set --
for name in $recordings; do
  set -- "$@" "$O/$name.jsonl"
done
python3 scripts/motion-audit/analyze.py "$@" --fail
