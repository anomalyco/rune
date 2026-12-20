#!/usr/bin/env bash
# Run BOTH revisions on the same Linux worker/toolchain with a shared target dir.
# First: ... save (or --save-baseline[=NAME]); on the candidate: ... check (or --baseline[=NAME]).
# Never silently bless a missing baseline.
set -euo pipefail

usage() {
  cat <<'EOF'
Usage: scripts/check-reference-instructions.sh [MODE] [--filter PATTERN] [FILTER]

Measure and compare `rune-ref` instruction counts (`Ir`) using Valgrind Callgrind.
Fails when any benchmark exceeds +0.5% instructions over its saved baseline.

Modes:
  check                     Compare against the baseline (default; name: main)
  save                      Record a new baseline (name: main)
  --baseline [NAME]         Compare against baseline NAME (or --baseline=NAME; default: main)
  --save-baseline [NAME]    Record baseline NAME (or --save-baseline=NAME; default: main)
  --list                    List matching benchmark scenes and exit

Options:
  --filter PATTERN          Run only benchmark scenes matching PATTERN (or --filter=PATTERN)
  -h, --help                Show this help message and exit

Baselines are stored under `${CARGO_TARGET_DIR:-.target}/callgrind-baseline`.
EOF
}

mode=""
baseline="main"
filter=""

set_mode() {
  local next="$1"
  if [ -n "$mode" ] && [ "$mode" != "$next" ]; then
    printf 'error: cannot combine %s and %s modes\n' "$mode" "$next" >&2
    usage >&2
    exit 2
  fi
  mode="$next"
}

set_filter() {
  local next="$1"
  local source="${2:-filter}"
  if [ -z "$next" ]; then
    printf 'error: %s requires a non-empty pattern\n' "$source" >&2
    usage >&2
    exit 2
  fi
  if [[ "$next" == -* ]]; then
    printf 'error: invalid %s pattern: %s\n' "$source" "$next" >&2
    usage >&2
    exit 2
  fi
  if [ -n "$filter" ]; then
    printf 'error: unexpected extra filter: %s\n' "$next" >&2
    usage >&2
    exit 2
  fi
  filter="$next"
}

while [ "$#" -gt 0 ]; do
  case "$1" in
    save)
      set_mode save
      shift
      ;;
    check)
      set_mode check
      shift
      ;;
    --save-baseline)
      set_mode save
      shift
      if [ "$#" -gt 0 ] && [[ "$1" != -* ]]; then
        baseline="$1"
        shift
      fi
      ;;
    --save-baseline=*)
      set_mode save
      baseline="${1#*=}"
      shift
      ;;
    --baseline)
      set_mode check
      shift
      if [ "$#" -gt 0 ] && [[ "$1" != -* ]]; then
        baseline="$1"
        shift
      fi
      ;;
    --baseline=*)
      set_mode check
      baseline="${1#*=}"
      shift
      ;;
    --list)
      set_mode list
      shift
      ;;
    --filter)
      shift
      if [ "$#" -eq 0 ] || [ -z "$1" ] || [[ "$1" == -* ]]; then
        echo 'error: --filter requires a non-empty pattern' >&2
        usage >&2
        exit 2
      fi
      set_filter "$1" --filter
      shift
      ;;
    --filter=*)
      set_filter "${1#*=}" --filter
      shift
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    -*)
      printf 'error: unknown option: %s\n' "$1" >&2
      usage >&2
      exit 2
      ;;
    *)
      set_filter "$1"
      shift
      ;;
  esac
done

mode="${mode:-check}"

if [[ ! "$baseline" =~ ^[A-Za-z0-9._-]+$ ]] || [ "$baseline" = "." ] || [ "$baseline" = ".." ]; then
  printf 'error: invalid baseline name: %s\n' "$baseline" >&2
  exit 2
fi

if [ "$(uname -s)" != "Linux" ]; then
  echo 'Linux + Valgrind required' >&2
  exit 1
fi
if [ "$mode" != "list" ] && ! command -v valgrind >/dev/null 2>&1; then
  echo 'error: valgrind is required (not found in PATH)' >&2
  exit 1
fi

if [ -n "${CARGO_TARGET_DIR:-}" ] && [[ "${CARGO_TARGET_DIR}" != /* ]]; then
  CARGO_TARGET_DIR="$(pwd)/${CARGO_TARGET_DIR}"
  export CARGO_TARGET_DIR
fi

repo_root="$(git rev-parse --show-toplevel 2>/dev/null || pwd)"
cd "$repo_root"

baseline_dir="${CARGO_TARGET_DIR:-.target}/callgrind-baseline"
env_file="${baseline_dir}/${baseline}.env"
tsv_file="${baseline_dir}/${baseline}.tsv"

tmp_dir=""
trap 'rm -rf "${tmp_dir:-}"' EXIT
tmp_dir="$(mktemp -d)"

write_env() {
  local dest="$1"
  {
    rustc -Vv
    valgrind --version
  } > "$dest"
}

if [ "$mode" = "check" ]; then
  if [ ! -f "$env_file" ] || [ ! -f "$tsv_file" ]; then
    printf "Missing baseline '%s' in %s: measure base revision with save / --save-baseline first\n" "$baseline" "$baseline_dir" >&2
    exit 1
  fi
  current_env="${tmp_dir}/current.env"
  write_env "$current_env"
  if ! cmp -s "$env_file" "$current_env"; then
    printf "error: toolchain/valgrind mismatch against baseline '%s' (%s)\n" "$baseline" "$env_file" >&2
    diff -u "$env_file" "$current_env" >&2 || true
    exit 1
  fi
fi

export RUSTC_WRAPPER=
export RUSTFLAGS="${RUSTFLAGS:-} -C llvm-args=-fp-contract=off"

build_log="${tmp_dir}/cargo-build.jsonl"
# Keep symbols so Callgrind can toggle collection around `bench_<scene>` alone
# (workspace `[profile.release]` sets `strip = "symbols"`).
cargo build --release --bench instructions -p rune-ref --locked \
  --config 'profile.release.strip="none"' \
  --config 'profile.release.incremental=false' \
  --message-format=json-render-diagnostics > "$build_log"

bin="$(awk '
  index($0, "\"reason\":\"compiler-artifact\"") &&
  index($0, "\"name\":\"instructions\"") &&
  index($0, "\"kind\":[\"bench\"]") {
    if (match($0, /"executable":"[^"]+"/)) {
      val = substr($0, RSTART + 14, RLENGTH - 15)
    }
  }
  END { print val }
' "$build_log")"

if [ -z "$bin" ] || [ ! -x "$bin" ]; then
  echo "error: failed to locate built 'instructions' benchmark binary" >&2
  exit 1
fi

list_args=(--list)
if [ -n "$filter" ]; then
  list_args+=("$filter")
fi

list_out="$("$bin" "${list_args[@]}")"
scenes=()
while IFS= read -r scene; do
  scene="${scene%$'\r'}"
  if [ -n "$scene" ]; then
    scenes+=("$scene")
  fi
done <<< "$list_out"

if [ "${#scenes[@]}" -eq 0 ]; then
  if [ -n "$filter" ]; then
    printf 'error: no benchmark matched filter: %s\n' "$filter" >&2
  else
    echo 'error: no benchmarks reported by instructions binary' >&2
  fi
  exit 1
fi

if [ "$mode" = "list" ]; then
  printf '%s\n' "${scenes[@]}"
  exit 0
fi

scene_ir=""
run_scene() {
  local scene="$1"
  local out_file="$2"
  local rc=0
  scene_ir=""
  valgrind \
    --quiet \
    --tool=callgrind \
    --cache-sim=no \
    --branch-sim=no \
    --collect-atstart=no \
    --toggle-collect="*bench_${scene}*" \
    --callgrind-out-file="$out_file" \
    "$bin" --exact "$scene" >&2 || rc=$?
  if [ "$rc" -ne 0 ]; then
    printf 'error: valgrind callgrind failed for scene %s (exit %d)\n' "$scene" "$rc" >&2
    return "$rc"
  fi
  local parsed_ir
  parsed_ir="$(awk '/^summary:[[:space:]]*/ { print $2; exit }' "$out_file")" || return $?
  if [[ ! "$parsed_ir" =~ ^[1-9][0-9]*$ ]]; then
    printf 'error: failed to read positive Ir summary for scene %s from %s\n' "$scene" "$out_file" >&2
    return 1
  fi
  scene_ir="$parsed_ir"
}

if [ "$mode" = "save" ]; then
  current_env="${tmp_dir}/current.env"
  write_env "$current_env"
  new_tsv="${tmp_dir}/baseline.tsv"
  : > "$new_tsv"
  if [ -n "$filter" ] && [ -f "$tsv_file" ]; then
    if [ ! -f "$env_file" ] || ! cmp -s "$env_file" "$current_env"; then
      printf "error: cannot update filtered scene(s) in baseline '%s' because the toolchain/valgrind environment changed; re-save without a filter\n" "$baseline" >&2
      exit 1
    fi
    cp "$tsv_file" "$new_tsv"
  fi

  for scene in "${scenes[@]}"; do
    out_file="${tmp_dir}/${scene}.callgrind.out"
    run_scene "$scene" "$out_file"
    ir="$scene_ir"
    printf '%s: %s Ir\n' "$scene" "$ir"
    awk -F'\t' -v s="$scene" -v v="$ir" '
      $1 == s { print s "\t" v; seen = 1; next }
      { print }
      END { if (!seen) print s "\t" v }
    ' "$new_tsv" > "${new_tsv}.tmp"
    mv "${new_tsv}.tmp" "$new_tsv"
  done

  mkdir -p "$baseline_dir"
  for scene in "${scenes[@]}"; do
    mv "${tmp_dir}/${scene}.callgrind.out" "${baseline_dir}/${baseline}.${scene}.callgrind.out"
  done
  mv "$current_env" "$env_file"
  mv "$new_tsv" "$tsv_file"
  printf "Saved baseline '%s' to %s\n" "$baseline" "$tsv_file"
  exit 0
fi

# 0.5% instruction-count regression gate (matches previous Ir soft limit).
failed=0
for scene in "${scenes[@]}"; do
  out_file="${tmp_dir}/${scene}.callgrind.out"
  run_scene "$scene" "$out_file"
  ir="$scene_ir"
  base_ir="$(awk -F'\t' -v s="$scene" '$1 == s { print $2; exit }' "$tsv_file")"
  if [[ ! "$base_ir" =~ ^[1-9][0-9]*$ ]]; then
    printf "error: missing baseline entry for scene '%s' in %s\n" "$scene" "$tsv_file" >&2
    failed=1
    continue
  fi
  if ! awk -v scene="$scene" -v base="$base_ir" -v curr="$ir" '
    BEGIN {
      diff = curr - base
      pct = (diff * 100.0) / base
      printf "%s: %s -> %s Ir (%+.3f%%)", scene, base, curr, pct
      if (diff * 200 > base) {
        print " [FAIL: exceeds +0.5% limit]"
        exit 1
      }
      print " [ok]"
    }
  '; then
    latest_out="${baseline_dir}/${baseline}.${scene}.latest.callgrind.out"
    mv "$out_file" "$latest_out"
    printf '  callgrind profile saved to %s\n' "$latest_out" >&2
    failed=1
  fi
done

exit "$failed"
