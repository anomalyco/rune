#!/usr/bin/env bash
# Build one or more Rune targets with `[profile.release-lean]` (`opt-level = "z"`,
# fat LTO, single codegen unit, `panic = "abort"`, stripped symbols) plus target-specific
# unwind-table and linker size flags, then print each executable's exact size.
#
# Usage:
#   ./scripts/build-release-lean.sh -p hello --no-default-features
#   ./scripts/build-release-lean.sh -p hello-floor --bin hello-floor
#   ./scripts/build-release-lean.sh -p hello-floor --bin hello-floor --target x86_64-unknown-linux-gnu
set -euo pipefail

usage() {
  cat <<'EOF'
Usage: scripts/build-release-lean.sh <cargo-build-args...>

Builds the requested Cargo target(s) using the workspace `release-lean` profile
with platform-appropriate unwind-table and linker size flags, and prints the
exact stripped binary size in bytes and KiB.

Examples:
  ./scripts/build-release-lean.sh -p hello --no-default-features
  ./scripts/build-release-lean.sh -p hello-floor --bin hello-floor
  ./scripts/build-release-lean.sh -p hello-floor --bin hello-floor --target x86_64-unknown-linux-gnu

Notes:
  - `-C force-unwind-tables=no` is probed against the active target via `rustc`
    and skipped automatically on targets that require unwind tables (e.g. Windows).
  - Existing `CARGO_ENCODED_RUSTFLAGS` (or `RUSTFLAGS`, if unset) is preserved
    with lean flags appended via `CARGO_ENCODED_RUSTFLAGS` (`\x1f`-separated).
  - Pass extra `cargo build` flags directly (e.g. `--features`, `--target`,
    `--locked`, `--example`, `--bin`). Multiple distinct `--target` flags are
    not supported in a single invocation.
EOF
}

if [ "$#" -eq 0 ]; then
  usage >&2
  exit 2
fi

target_triple=""
has_message_format=0
expect_target=0

set_target_triple() {
  local val="$1"
  if [ -z "$val" ]; then
    printf 'error: --target requires a non-empty value\n' >&2
    exit 2
  fi
  if [ -n "$target_triple" ] && [ "$target_triple" != "$val" ]; then
    printf 'error: multiple distinct --target values are not supported (%s, %s)\n' "$target_triple" "$val" >&2
    exit 2
  fi
  target_triple="$val"
}

for arg in "$@"; do
  if [ "$expect_target" -eq 1 ]; then
    set_target_triple "$arg"
    expect_target=0
    continue
  fi
  case "$arg" in
    --) break ;;
    -h|--help)
      usage
      exit 0
      ;;
    --target)
      expect_target=1
      ;;
    --target=*)
      set_target_triple "${arg#--target=}"
      ;;
    --message-format|--message-format=*)
      has_message_format=1
      ;;
  esac
done

if [ "$expect_target" -eq 1 ]; then
  printf 'error: --target requires a value\n' >&2
  exit 2
fi

if [ -z "$target_triple" ] && [ -n "${CARGO_BUILD_TARGET:-}" ]; then
  target_triple="$CARGO_BUILD_TARGET"
fi

tmp_dir=""
cleanup() {
  if [ -n "$tmp_dir" ] && [ -d "$tmp_dir" ]; then
    rm -rf "$tmp_dir"
  fi
}
trap cleanup EXIT

rustc_bin="${RUSTC:-rustc}"
host_triple="$("$rustc_bin" -vV 2>/dev/null | sed -n 's/^host: //p' | tr -d '\r' || true)"
effective_triple="${target_triple:-$host_triple}"

rustc_supports_no_unwind_tables() {
  local rustc_args=(-C panic=abort -C force-unwind-tables=no --print cfg)
  if [ -n "$target_triple" ]; then
    rustc_args=(--target "$target_triple" "${rustc_args[@]}")
  fi
  "$rustc_bin" "${rustc_args[@]}" >/dev/null 2>&1
}

rustc_supports_link_arg() {
  local link_arg="$1"
  local probe_dir
  probe_dir=$(mktemp -d "${tmp_dir}/probe.XXXXXX") || return 1
  local rustc_args=(--crate-type bin --edition 2021 -C "link-arg=${link_arg}" -o "${probe_dir}/probe")
  if [ -n "$target_triple" ]; then
    rustc_args+=(--target "$target_triple")
  fi
  if [ -n "$effective_triple" ]; then
    local env_key
    env_key="CARGO_TARGET_$(printf '%s' "$effective_triple" | tr '[:lower:].-' '[:upper:]__')_LINKER"
    if [[ "$env_key" =~ ^[A-Z0-9_]+$ ]] && [ -n "${!env_key:-}" ]; then
      rustc_args+=(-C "linker=${!env_key}")
    fi
  fi
  rustc_args+=(-)
  if printf 'fn main() {}\n' | "$rustc_bin" "${rustc_args[@]}" >/dev/null 2>&1; then
    rm -rf "$probe_dir"
    return 0
  fi
  rm -rf "$probe_dir"
  return 1
}

tmp_dir=$(mktemp -d)

platform_id="${effective_triple:-$(uname -s 2>/dev/null || printf 'unknown')}"

lean_flags=()
if rustc_supports_no_unwind_tables; then
  lean_flags+=(-C force-unwind-tables=no)
fi

case "$platform_id" in
  *-linux-*|Linux|linux)
    lean_flags+=(-C link-arg=-Wl,--no-eh-frame-hdr)
    if rustc_supports_link_arg "-Wl,-z,pack-relative-relocs"; then
      lean_flags+=(-C link-arg=-Wl,-z,pack-relative-relocs)
    fi
    ;;
  *-apple-*|Darwin|darwin)
    lean_flags+=(-C link-arg=-Wl,-dead_strip)
    ;;
  *-windows-*|MINGW*|MSYS*|CYGWIN*|Windows_NT)
    ;;
esac

sep=$'\x1f'
set_encoded_rustflags=0
encoded_rustflags=""
append_encoded() {
  local item
  for item in "$@"; do
    if [ -n "$encoded_rustflags" ]; then
      encoded_rustflags="${encoded_rustflags}${sep}${item}"
    else
      encoded_rustflags="$item"
    fi
  done
}

if [ "${#lean_flags[@]}" -gt 0 ]; then
  set_encoded_rustflags=1
  if [ "${CARGO_ENCODED_RUSTFLAGS+x}" = "x" ]; then
    encoded_rustflags="$CARGO_ENCODED_RUSTFLAGS"
    append_encoded "${lean_flags[@]}"
  else
    existing_flags=()
    if [ -n "${RUSTFLAGS:-}" ]; then
      IFS=$' \t\r\n' read -r -d '' -a existing_flags < <(printf '%s' "$RUSTFLAGS") || true
    fi
    if [ "${#existing_flags[@]}" -gt 0 ]; then
      append_encoded "${existing_flags[@]}"
    fi
    append_encoded "${lean_flags[@]}"
  fi
fi

run_cargo() {
  if [ "$set_encoded_rustflags" -eq 1 ]; then
    CARGO_ENCODED_RUSTFLAGS="$encoded_rustflags" cargo build --profile release-lean "$@"
  else
    cargo build --profile release-lean "$@"
  fi
}

if [ "$has_message_format" -eq 1 ]; then
  run_cargo "$@"
  exit "$?"
fi

json_log="${tmp_dir}/cargo-messages.jsonl"
exe_list="${tmp_dir}/executables.txt"
run_cargo --message-format=json-render-diagnostics "$@" > "$json_log"

js_extract='
const fs = require("fs");
const seen = new Set();
for (const line of fs.readFileSync(process.env.JSON_LOG, "utf8").split(/\r?\n/)) {
  if (!line.startsWith("{")) continue;
  const msg = JSON.parse(line);
  if (msg.reason === "compiler-artifact" && msg.executable && !seen.has(msg.executable)) {
    seen.add(msg.executable);
    console.log(msg.executable);
  }
}
'

parser_found=1
if command -v python3 >/dev/null 2>&1 && python3 -c '' >/dev/null 2>&1; then
  python3 - "$json_log" > "$exe_list" <<'PY'
import json, sys
seen = set()
with open(sys.argv[1], "r", encoding="utf-8") as fh:
    for line in fh:
        line = line.strip()
        if not line.startswith("{"):
            continue
        msg = json.loads(line)
        if msg.get("reason") != "compiler-artifact":
            continue
        exe = msg.get("executable")
        if exe and exe not in seen:
            seen.add(exe)
            print(exe)
PY
elif command -v bun >/dev/null 2>&1; then
  JSON_LOG="$json_log" bun -e "$js_extract" > "$exe_list"
elif command -v node >/dev/null 2>&1; then
  JSON_LOG="$json_log" node -e "$js_extract" > "$exe_list"
elif command -v jq >/dev/null 2>&1; then
  jq -r 'select(.reason == "compiler-artifact" and .executable != null) | .executable' "$json_log" | awk '!seen[$0]++' > "$exe_list"
else
  parser_found=0
  : > "$exe_list"
fi

printed=0
while IFS= read -r exe || [ -n "$exe" ]; do
  exe="${exe%$'\r'}"
  [ -n "$exe" ] || continue
  if [ -f "$exe" ]; then
    bytes=$(wc -c < "$exe" | tr -d '[:space:]')
    kib=$(awk -v b="$bytes" 'BEGIN { printf "%.2f", b / 1024.0 }')
    printf 'release-lean: %s: %s bytes (%s KiB)\n' "$exe" "$bytes" "$kib"
    printed=$((printed + 1))
  fi
done < "$exe_list"

if [ "$printed" -eq 0 ]; then
  if [ "$parser_found" -eq 0 ]; then
    printf 'release-lean: warning: build succeeded, but no JSON parser (python3, bun, node, jq) was found to extract executable sizes\n' >&2
    exit 1
  fi
  printf 'release-lean: build succeeded (no executable artifacts emitted)\n' >&2
fi