#!/usr/bin/env bash
# Build one or more Rune targets with `[profile.release-lean]` (`opt-level = "z"`,
# fat LTO, single codegen unit, `panic = "abort"`, stripped symbols) plus target-specific
# unwind-table and linker size flags, then print each executable's exact size.
#
# Usage:
#   ./scripts/build-release-lean.sh -p hello-400k
#   ./scripts/build-release-lean.sh -p hello --no-default-features
#   ./scripts/build-release-lean.sh -p hello-floor --bin hello-floor --target x86_64-unknown-linux-gnu
#   ./scripts/build-release-lean.sh --keep-eh-frame -p hello-400k
#   RUSTUP_TOOLCHAIN=nightly ./scripts/build-release-lean.sh --build-std -p hello-400k
set -euo pipefail

usage() {
  cat <<'EOF'
Usage: scripts/build-release-lean.sh [options] <cargo-build-args...>

Builds the requested Cargo target(s) using the workspace `release-lean` profile
with platform-appropriate unwind-table and linker size flags, and prints the
exact stripped binary size in bytes and KiB.

Options:
  --keep-eh-frame   Keep unwind tables (`-C force-unwind-tables=no` is skipped),
                    preserve `.eh_frame`, `.eh_frame_hdr`, and `.comment` on
                    Linux ELF targets (also omits `-Wl,--no-eh-frame-hdr`), and
                    skip macOS `-Wl,-no_exported_symbols` / `-Wl,-x` symbol
                    stripping. Enabled automatically when `--test`, `--tests`,
                    `--bench`, `--benches`, or `--all-targets` is passed.
  --build-std       Rebuild `std` from source with
                    `-Z build-std=std,panic_abort`,
                    `-Z build-std-features=optimize_for_size`,
                    `-Z unstable-options -C panic=immediate-abort`, and
                    `-Z location-detail=none`. Requires a nightly `rustc` with
                    the `rust-src` component installed; defaults `--target` to
                    the host triple when omitted. Off by default (stable `rustc`
                    compatible).
  -h, --help        Show this help message and exit.

Examples:
  ./scripts/build-release-lean.sh -p hello-400k
  ./scripts/build-release-lean.sh -p hello --no-default-features
  ./scripts/build-release-lean.sh -p hello-floor --bin hello-floor --target x86_64-unknown-linux-gnu
  ./scripts/build-release-lean.sh --keep-eh-frame -p hello-400k
  RUSTUP_TOOLCHAIN=nightly ./scripts/build-release-lean.sh --build-std -p hello-400k

Notes:
  - Unless `--keep-eh-frame` is active, `-C force-unwind-tables=no` is probed
    against the active target via `rustc` and skipped automatically on targets
    that require unwind tables (e.g. Windows).
  - On Linux ELF targets, passes `-Wl,--gc-sections` and probes
    `-Wl,--icf=all` (used by `lld` and `mold`; skipped on GNU `ld.bfd`) and
    `-Wl,-z,pack-relative-relocs`.
  - Unless `--keep-eh-frame` is active, Linux ELF builds (`panic = "abort"`):
      1. Default `--target` to the host triple when neither `--target` nor
         `CARGO_BUILD_TARGET` is set, so Cargo applies `CARGO_ENCODED_RUSTFLAGS`
         only to target crates and not host build scripts or proc-macros (which
         still unwind into `rustc`). Output lands under
         `<target-dir>/<triple>/release-lean/`.
      2. Pass `-Wl,--no-eh-frame-hdr` and discard `.eh_frame`, `.eh_frame.*`,
         `.eh_frame_hdr`, `.comment`, and `.comment.*` via a probed supplemental
         linker script (`INSERT AFTER .text`) written to a stable path in the
         Cargo target directory (avoiding dead `PT_LOAD` padding on both `lld`
         and `ld.bfd` and avoiding unnecessary Cargo rebuilds). If the active
         linker rejects `SECTIONS` (e.g. `mold`), the script falls back to
         stripping those sections post-link with `objcopy` or `llvm-objcopy` via
         a staged copy (leaving the original untouched if stripping, permission
         restoration, or replacement fails, or if neither tool is installed).
  - On Apple targets, passes `-Wl,-dead_strip`. On macOS (`*-apple-darwin*`,
    excluding `*-apple-ios*` and other Apple OS targets), defaults `--target`
    to the host triple when neither `--target` nor `CARGO_BUILD_TARGET` is set
    so Cargo applies `CARGO_ENCODED_RUSTFLAGS` only to target crates and not
    host build scripts or proc-macros (output lands under
    `<target-dir>/<triple>/release-lean/`). Unless `--keep-eh-frame`, `--lib`,
    the `hot` feature (`--features` / `-F`), or `--all-features` is passed,
    probes and appends `-Wl,-no_exported_symbols` and `-Wl,-x` to reclaim
    Mach-O `__LINKEDIT` size while keeping library exports and hot-reload
    symbols intact.
  - Existing `CARGO_ENCODED_RUSTFLAGS` or `RUSTFLAGS` is preserved following
    Cargo precedence; when both are unset, `target.<triple>.rustflags` from
    `.cargo/config.toml` and `CARGO_TARGET_<TRIPLE>_RUSTFLAGS` (or
    `build.rustflags` / `CARGO_BUILD_RUSTFLAGS`) are preserved and appended with
    lean flags via `CARGO_ENCODED_RUSTFLAGS` (`\x1f`-separated). Target linker
    settings (`CARGO_TARGET_<TRIPLE>_LINKER`, `.cargo/config.toml`) and
    linker-selection flags are forwarded to linker probes.
  - Pass extra `cargo build` flags directly (e.g. `--features`, `--target`,
    `--target-dir`, `--locked`, `--example`, `--bin`). Multiple distinct
    `--target` flags are not supported in a single invocation.
EOF
}

if [ "$#" -eq 0 ]; then
  usage >&2
  exit 2
fi

script_dir="$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)"

cargo_args=()
cargo_extra_args=()
target_triple=""
target_dir_arg=""
has_message_format=0
keep_eh_frame=0
keep_eh_frame_explicit=0
has_unwind_targets=0
has_lib=0
has_hot_feature=0
use_build_std=0
expect_target=0
expect_target_dir=0
expect_features=0
after_dd=0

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

feature_list_has_hot() {
  local raw="$1"
  local feats=()
  local feat=""
  IFS=$', \t\r\n' read -r -d '' -a feats < <(printf '%s' "$raw") || true
  if [ "${#feats[@]}" -eq 0 ]; then
    return 1
  fi
  for feat in "${feats[@]}"; do
    if [ -n "$feat" ] && [ "${feat##*/}" = "hot" ]; then
      return 0
    fi
  done
  return 1
}

for arg in "$@"; do
  if [ "$after_dd" -eq 1 ]; then
    cargo_args+=("$arg")
    continue
  fi
  if [ "$expect_target" -eq 1 ]; then
    set_target_triple "$arg"
    cargo_args+=("$arg")
    expect_target=0
    continue
  fi
  if [ "$expect_target_dir" -eq 1 ]; then
    if [ -z "$arg" ]; then
      printf 'error: --target-dir requires a non-empty value\n' >&2
      exit 2
    fi
    target_dir_arg="$arg"
    cargo_args+=("$arg")
    expect_target_dir=0
    continue
  fi
  if [ "$expect_features" -eq 1 ]; then
    if feature_list_has_hot "$arg"; then
      has_hot_feature=1
    fi
    cargo_args+=("$arg")
    expect_features=0
    continue
  fi
  case "$arg" in
    --)
      after_dd=1
      cargo_args+=("$arg")
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    --keep-eh-frame)
      keep_eh_frame=1
      keep_eh_frame_explicit=1
      ;;
    --build-std)
      use_build_std=1
      ;;
    --test|--test=*|--tests|--bench|--bench=*|--benches|--all-targets)
      has_unwind_targets=1
      cargo_args+=("$arg")
      ;;
    --lib)
      has_lib=1
      cargo_args+=("$arg")
      ;;
    --all-features)
      # --all-features may activate a package's `hot` feature.
      has_hot_feature=1
      cargo_args+=("$arg")
      ;;
    --features)
      expect_features=1
      cargo_args+=("$arg")
      ;;
    --features=*)
      if feature_list_has_hot "${arg#--features=}"; then
        has_hot_feature=1
      fi
      cargo_args+=("$arg")
      ;;
    -[!-]*)
      # Scan grouped short options (e.g. `-vFhot`, `-vF hot`, `-vvF rune/hot`,
      # `-rFhot`) past flag-only short options (`-v`, `-q`, `-r`) and stop at
      # the first value-taking option (`-F`, `-p`, `-j`, `-Z`, `-C`, or any
      # unknown flag) so values like `-pFhot` are not mistaken for `-F hot`.
      short_cluster="${arg#-}"
      short_len="${#short_cluster}"
      short_i=0
      while [ "$short_i" -lt "$short_len" ]; do
        short_ch="${short_cluster:$short_i:1}"
        case "$short_ch" in
          v|q|r)
            ;;
          F)
            short_rest="${short_cluster:$((short_i + 1))}"
            if [ -z "$short_rest" ]; then
              expect_features=1
            elif feature_list_has_hot "${short_rest#=}"; then
              has_hot_feature=1
            fi
            break
            ;;
          *)
            break
            ;;
        esac
        short_i=$((short_i + 1))
      done
      cargo_args+=("$arg")
      ;;
    --target)
      expect_target=1
      cargo_args+=("$arg")
      ;;
    --target=*)
      set_target_triple "${arg#--target=}"
      cargo_args+=("$arg")
      ;;
    --target-dir)
      expect_target_dir=1
      cargo_args+=("$arg")
      ;;
    --target-dir=*)
      val="${arg#--target-dir=}"
      if [ -z "$val" ]; then
        printf 'error: --target-dir requires a non-empty value\n' >&2
        exit 2
      fi
      target_dir_arg="$val"
      cargo_args+=("$arg")
      ;;
    --message-format|--message-format=*)
      has_message_format=1
      cargo_args+=("$arg")
      ;;
    *)
      cargo_args+=("$arg")
      ;;
  esac
done

if [ "$expect_target" -eq 1 ]; then
  printf 'error: --target requires a value\n' >&2
  exit 2
fi

if [ "$expect_target_dir" -eq 1 ]; then
  printf 'error: --target-dir requires a value\n' >&2
  exit 2
fi

if [ "$expect_features" -eq 1 ]; then
  printf 'error: --features/-F requires a value\n' >&2
  exit 2
fi

if [ "${#cargo_args[@]}" -eq 0 ]; then
  usage >&2
  exit 2
fi

if [ "$has_unwind_targets" -eq 1 ]; then
  keep_eh_frame=1
  if [ "$keep_eh_frame_explicit" -eq 0 ]; then
    printf 'release-lean: note: keeping unwind tables and .eh_frame because tests/benches may unwind\n' >&2
  fi
fi

if [ -z "$target_triple" ] && [ -n "${CARGO_BUILD_TARGET:-}" ]; then
  target_triple="$CARGO_BUILD_TARGET"
fi

tmp_dir=""
active_strip_tmp=""
cleanup() {
  if [ -n "$active_strip_tmp" ] && [ -e "$active_strip_tmp" ]; then
    rm -f "$active_strip_tmp" 2>/dev/null || true
  fi
  if [ -n "$tmp_dir" ] && [ -d "$tmp_dir" ]; then
    rm -rf "$tmp_dir"
  fi
}
trap cleanup EXIT

rustc_bin="${RUSTC:-rustc}"
cargo_bin="${CARGO:-cargo}"
rustc_version_info="$("$rustc_bin" -vV 2>/dev/null | tr -d '\r' || true)"
host_triple="$(printf '%s\n' "$rustc_version_info" | sed -n 's/^host: //p')"
rustc_release="$(printf '%s\n' "$rustc_version_info" | sed -n 's/^release: //p')"
effective_triple="${target_triple:-$host_triple}"

lean_flags=()
target_dir_display="${target_dir_arg:-${CARGO_TARGET_DIR:-target}}"

ensure_explicit_target() {
  local reason="$1"
  if [ -n "$target_triple" ]; then
    return 0
  fi
  if [ -z "$host_triple" ]; then
    if [ "$reason" = "build-std" ]; then
      printf 'error: --build-std requires --target <triple> (could not determine host triple from %s -vV)\n' "$rustc_bin" >&2
      exit 2
    fi
    return 1
  fi
  target_triple="$host_triple"
  effective_triple="$host_triple"
  cargo_extra_args+=(--target "$host_triple")
  if [ "$reason" = "isolate" ]; then
    printf 'release-lean: note: passing --target %s to isolate target lean flags from host build scripts and proc-macros (artifacts in %s/%s/release-lean/)\n' \
      "$host_triple" "$target_dir_display" "$host_triple" >&2
  fi
  return 0
}

if [ "$use_build_std" -eq 1 ]; then
  case "$rustc_release" in
    *-nightly*)
      ;;
    *)
      printf 'error: --build-std requires a nightly rustc (active: %s); run with RUSTUP_TOOLCHAIN=nightly or rustup run nightly\n' "${rustc_release:-unknown}" >&2
      exit 2
      ;;
  esac
  rustc_sysroot="$("$rustc_bin" --print sysroot 2>/dev/null | tr -d '\r' || true)"
  if [ -z "$rustc_sysroot" ] || [ ! -f "${rustc_sysroot}/lib/rustlib/src/rust/library/std/Cargo.toml" ]; then
    printf 'error: --build-std requires the rust-src component (not found under %s/lib/rustlib/src/rust); install it with: rustup component add rust-src --toolchain nightly\n' "${rustc_sysroot:-<unknown-sysroot>}" >&2
    exit 2
  fi
  ensure_explicit_target "build-std"
  # Current nightly rejects `-Z build-std-features=panic_immediate_abort` in
  # `core/src/panicking.rs`; immediate-abort is selected via `-C panic=immediate-abort`.
  cargo_extra_args+=(-Z build-std=std,panic_abort -Z build-std-features=optimize_for_size)
  lean_flags+=(-Z unstable-options -C panic=immediate-abort -Z location-detail=none)
fi

platform_id="${effective_triple:-$(uname -s 2>/dev/null || printf 'unknown')}"
is_linux_target=0
is_macos_target=0
case "$platform_id" in
  *-linux-*|Linux|linux)
    is_linux_target=1
    ;;
  *-apple-darwin*|Darwin|darwin)
    is_macos_target=1
    ;;
esac

if { [ "$is_linux_target" -eq 1 ] && [ "$keep_eh_frame" -eq 0 ]; } || [ "$is_macos_target" -eq 1 ]; then
  ensure_explicit_target "isolate" || true
fi

# Read target.<triple>.linker, target.<triple>.rustflags, and build.rustflags
# from Cargo's config hierarchy ($PWD up to /, then CARGO_HOME). Emits lines:
#   LINKER:<value>   (nearest config wins)
#   FLAG:<token>     (outermost to innermost for target.<triple>.rustflags)
#   BFLAG:<token>    (outermost to innermost for build.rustflags)
read_cargo_target_config() {
  local triple="$1"
  if [ -z "$triple" ]; then
    return 0
  fi
  if command -v python3 >/dev/null 2>&1 && python3 -c 'import tomllib' >/dev/null 2>&1; then
    python3 - "$triple" <<'PY' 2>/dev/null || true
import os, sys, tomllib

triple = sys.argv[1]
files = []
seen = set()
cur = os.getcwd()
while True:
    for name in ("config.toml", "config"):
        cand = os.path.join(cur, ".cargo", name)
        if os.path.isfile(cand):
            real = os.path.realpath(cand)
            if real not in seen:
                seen.add(real)
                files.append(cand)
            break
    parent = os.path.dirname(cur)
    if parent == cur:
        break
    cur = parent

cargo_home = os.environ.get("CARGO_HOME") or os.path.join(os.path.expanduser("~"), ".cargo")
for name in ("config.toml", "config"):
    cand = os.path.join(cargo_home, name)
    if os.path.isfile(cand):
        real = os.path.realpath(cand)
        if real not in seen:
            seen.add(real)
            files.append(cand)
        break

parsed = []
for path in files:
    try:
        with open(path, "rb") as fh:
            parsed.append(tomllib.load(fh))
    except (OSError, ValueError):
        pass

for data in parsed:
    t = data.get("target")
    if isinstance(t, dict):
        entry = t.get(triple)
        if isinstance(entry, dict) and isinstance(entry.get("linker"), str) and entry["linker"]:
            print("LINKER:" + entry["linker"])
            break

def emit_flags(prefix, val):
    if isinstance(val, list):
        for item in val:
            if isinstance(item, str):
                print(prefix + item)
    elif isinstance(val, str):
        for item in val.split():
            print(prefix + item)

for data in reversed(parsed):
    t = data.get("target")
    if isinstance(t, dict):
        entry = t.get(triple)
        if isinstance(entry, dict) and "rustflags" in entry:
            emit_flags("FLAG:", entry["rustflags"])
    b = data.get("build")
    if isinstance(b, dict) and "rustflags" in b:
        emit_flags("BFLAG:", b["rustflags"])
PY
    return 0
  fi

  # Fallback when python3 lacks tomllib: scan exact [target.<triple>] sections
  # for linker = "..." and single-line rustflags = [...] / "...".
  local cfg_files=()
  local cur="$PWD"
  local cand=""
  local name=""
  while :; do
    for name in config.toml config; do
      cand="${cur}/.cargo/${name}"
      if [ -f "$cand" ]; then
        cfg_files+=("$cand")
        break
      fi
    done
    local parent
    parent="$(dirname -- "$cur")"
    [ "$parent" = "$cur" ] && break
    cur="$parent"
  done
  local cargo_home="${CARGO_HOME:-}"
  if [ -z "$cargo_home" ] && [ -n "${HOME:-}" ]; then
    cargo_home="${HOME}/.cargo"
  fi
  if [ -n "$cargo_home" ]; then
    for name in config.toml config; do
      cand="${cargo_home}/${name}"
      if [ -f "$cand" ]; then
        local seen=0
        local existing=""
        if [ "${#cfg_files[@]}" -gt 0 ]; then
          for existing in "${cfg_files[@]}"; do
            if [ "$existing" -ef "$cand" ]; then
              seen=1
              break
            fi
          done
        fi
        if [ "$seen" -eq 0 ]; then
          cfg_files+=("$cand")
        fi
        break
      fi
    done
  fi
  [ "${#cfg_files[@]}" -gt 0 ] || return 0

  local found_linker=0
  local f=""
  for f in "${cfg_files[@]}"; do
    if [ "$found_linker" -eq 0 ]; then
      local lnk
      lnk="$(awk -v tr="$triple" '
        function unquote(s) {
          sub(/^[ \t]+/, "", s); sub(/[ \t\r]+$/, "", s)
          if (substr(s,1,1) == "\"" && substr(s,length(s),1) == "\"") return substr(s,2,length(s)-2)
          if (substr(s,1,1) == "\047" && substr(s,length(s),1) == "\047") return substr(s,2,length(s)-2)
          return ""
        }
        /^[ \t]*\[/ {
          hdr = $0; sub(/^[ \t]*\[[ \t]*/, "", hdr); sub(/[ \t]*\].*$/, "", hdr)
          in_t = (hdr == "target." tr || hdr == "target.\"" tr "\"" || hdr == "target.\047" tr "\047")
          next
        }
        in_t && /^[ \t]*linker[ \t]*=/ {
          v = $0; sub(/^[^=]*=/, "", v); sub(/[ \t]*#.*$/, "", v)
          u = unquote(v); if (u != "") { print u; exit }
        }
      ' "$f" 2>/dev/null || true)"
      if [ -n "$lnk" ]; then
        printf 'LINKER:%s\n' "$lnk"
        found_linker=1
      fi
    fi
  done

  local idx=$(( ${#cfg_files[@]} - 1 ))
  while [ "$idx" -ge 0 ]; do
    f="${cfg_files[$idx]}"
    awk -v tr="$triple" '
      function emit_list(pref, v,   n, i, ch, q, cur, tok) {
        sub(/^[ \t]+/, "", v); sub(/[ \t\r]+$/, "", v)
        if (substr(v,1,1) == "[") {
          v = substr(v,2); sub(/\][ \t]*$/, "", v)
          q = ""; cur = ""; n = length(v)
          for (i = 1; i <= n; i++) {
            ch = substr(v, i, 1)
            if (q == "") {
              if (ch == "\"" || ch == "\047") { q = ch; cur = "" }
            } else if (ch == "\\" && q == "\"" && i < n) {
              i++; cur = cur substr(v, i, 1)
            } else if (ch == q) {
              print pref cur; q = ""
            } else {
              cur = cur ch
            }
          }
        } else if (substr(v,1,1) == "\"" || substr(v,1,1) == "\047") {
          v = substr(v,2,length(v)-2)
          n = split(v, tok, /[ \t]+/)
          for (i = 1; i <= n; i++) if (tok[i] != "") print pref tok[i]
        }
      }
      /^[ \t]*\[/ {
        hdr = $0; sub(/^[ \t]*\[[ \t]*/, "", hdr); sub(/[ \t]*\].*$/, "", hdr)
        sec = ""
        if (hdr == "target." tr || hdr == "target.\"" tr "\"" || hdr == "target.\047" tr "\047") sec = "FLAG:"
        else if (hdr == "build") sec = "BFLAG:"
        next
      }
      sec != "" && /^[ \t]*rustflags[ \t]*=/ {
        v = $0; sub(/^[^=]*=/, "", v); sub(/[ \t]*#.*$/, "", v)
        emit_list(sec, v)
      }
    ' "$f" 2>/dev/null || true
    idx=$((idx - 1))
  done
}

cargo_config_linker=""
cfg_target_flags=()
cfg_build_flags=()
while IFS= read -r cfg_line || [ -n "$cfg_line" ]; do
  cfg_line="${cfg_line%$'\r'}"
  case "$cfg_line" in
    LINKER:*)
      cargo_config_linker="${cfg_line#LINKER:}"
      ;;
    FLAG:*)
      cfg_target_flags+=("${cfg_line#FLAG:}")
      ;;
    BFLAG:*)
      cfg_build_flags+=("${cfg_line#BFLAG:}")
      ;;
  esac
done < <(read_cargo_target_config "$effective_triple")

target_env_prefix=""
if [ -n "$effective_triple" ]; then
  candidate_prefix="CARGO_TARGET_$(printf '%s' "$effective_triple" | tr '[:lower:].-' '[:upper:]__')"
  if [[ "$candidate_prefix" =~ ^[A-Z0-9_]+$ ]]; then
    target_env_prefix="$candidate_prefix"
  fi
fi

probe_target_linker="$cargo_config_linker"
if [ -n "$target_env_prefix" ]; then
  linker_env_key="${target_env_prefix}_LINKER"
  if [ -n "${!linker_env_key:-}" ]; then
    probe_target_linker="${!linker_env_key}"
  fi
fi

existing_flags=()
if [ "${CARGO_ENCODED_RUSTFLAGS+x}" = "x" ]; then
  if [ -n "$CARGO_ENCODED_RUSTFLAGS" ]; then
    IFS=$'\x1f' read -r -d '' -a existing_flags < <(printf '%s' "$CARGO_ENCODED_RUSTFLAGS") || true
  fi
elif [ "${RUSTFLAGS+x}" = "x" ]; then
  if [ -n "$RUSTFLAGS" ]; then
    IFS=$' \t\r\n' read -r -d '' -a existing_flags < <(printf '%s' "$RUSTFLAGS") || true
  fi
else
  if [ "${#cfg_target_flags[@]}" -gt 0 ]; then
    existing_flags+=("${cfg_target_flags[@]}")
  fi
  if [ -n "$target_env_prefix" ]; then
    rf_env_key="${target_env_prefix}_RUSTFLAGS"
    if [ -n "${!rf_env_key:-}" ]; then
      env_target_flags=()
      IFS=$' \t\r\n' read -r -d '' -a env_target_flags < <(printf '%s' "${!rf_env_key}") || true
      if [ "${#env_target_flags[@]}" -gt 0 ]; then
        existing_flags+=("${env_target_flags[@]}")
      fi
    fi
  fi
  if [ "${#existing_flags[@]}" -eq 0 ]; then
    if [ "${#cfg_build_flags[@]}" -gt 0 ]; then
      existing_flags+=("${cfg_build_flags[@]}")
    fi
    if [ -n "${CARGO_BUILD_RUSTFLAGS:-}" ]; then
      env_build_flags=()
      IFS=$' \t\r\n' read -r -d '' -a env_build_flags < <(printf '%s' "$CARGO_BUILD_RUSTFLAGS") || true
      if [ "${#env_build_flags[@]}" -gt 0 ]; then
        existing_flags+=("${env_build_flags[@]}")
      fi
    fi
  fi
fi

probe_linker_flags=()
prev_is_c=0
if [ "${#existing_flags[@]}" -gt 0 ]; then
  for tok in "${existing_flags[@]}"; do
    if [ "$prev_is_c" -eq 1 ]; then
      prev_is_c=0
      case "$tok" in
        linker=*|linker-flavor=*|linker-features=*|link-arg=-fuse-ld=*|link-arg=--ld-path=*|link-arg=-B*)
          probe_linker_flags+=(-C "$tok")
          ;;
      esac
      continue
    fi
    case "$tok" in
      -C)
        prev_is_c=1
        ;;
      -Clinker=*|-Clinker-flavor=*|-Clinker-features=*|-Clink-arg=-fuse-ld=*|-Clink-arg=--ld-path=*|-Clink-arg=-B*)
        probe_linker_flags+=("$tok")
        ;;
    esac
  done
fi

to_native_path() {
  local p="$1"
  if command -v cygpath >/dev/null 2>&1; then
    cygpath -m "$p"
  else
    printf '%s\n' "$p"
  fi
}

rustc_supports_no_unwind_tables() {
  local rustc_args=(-C panic=abort -C force-unwind-tables=no --print cfg)
  if [ -n "$target_triple" ]; then
    rustc_args=(--target "$target_triple" "${rustc_args[@]}")
  fi
  "$rustc_bin" "${rustc_args[@]}" >/dev/null 2>&1
}

probe_link_arg() {
  local link_arg="$1"
  local probe_out="$2"
  local rustc_args=(--crate-type bin --edition 2021)
  if [ -n "$target_triple" ]; then
    rustc_args+=(--target "$target_triple")
  fi
  if [ -n "$probe_target_linker" ]; then
    rustc_args+=(-C "linker=${probe_target_linker}")
  fi
  if [ "${#probe_linker_flags[@]}" -gt 0 ]; then
    rustc_args+=("${probe_linker_flags[@]}")
  fi
  rustc_args+=(-C "link-arg=${link_arg}" -o "$probe_out" -)
  printf 'fn main() {}\n' | "$rustc_bin" "${rustc_args[@]}" >/dev/null 2>&1
}

rustc_supports_link_arg() {
  local link_arg="$1"
  local probe_dir
  probe_dir=$(mktemp -d "${tmp_dir}/probe.XXXXXX") || return 1
  local probe_out="${probe_dir}/probe"
  local rc=1
  if probe_link_arg "$link_arg" "$(to_native_path "$probe_out")"; then
    rc=0
  fi
  rm -rf "$probe_dir"
  return "$rc"
}

prepare_discard_ld_script() {
  local state_dir=""
  if [ -n "$target_dir_arg" ]; then
    state_dir="$target_dir_arg"
  elif [ -n "${CARGO_TARGET_DIR:-}" ]; then
    state_dir="$CARGO_TARGET_DIR"
  elif [ -f "${script_dir}/../Cargo.toml" ]; then
    state_dir="${script_dir}/../target"
  else
    state_dir="$tmp_dir"
  fi

  if ! mkdir -p "$state_dir" 2>/dev/null; then
    state_dir="$tmp_dir"
  fi

  local abs_dir
  abs_dir="$(CDPATH='' cd -- "$state_dir" 2>/dev/null && pwd)" || abs_dir="$tmp_dir"
  local dest="${abs_dir}/release-lean-discard-eh-frame.ld"
  local staging="${tmp_dir}/release-lean-discard-eh-frame.ld"

  cat > "$staging" <<'EOF'
SECTIONS {
  /DISCARD/ : {
    *(.eh_frame)
    *(.eh_frame.*)
    *(.eh_frame_hdr)
    *(.comment)
    *(.comment.*)
  }
}
INSERT AFTER .text;
EOF

  if [ ! -f "$dest" ] || ! cmp -s "$staging" "$dest"; then
    local tmp_dest="${dest}.tmp.$$"
    if ! cp "$staging" "$tmp_dest" 2>/dev/null || ! mv -f "$tmp_dest" "$dest" 2>/dev/null; then
      rm -f "$tmp_dest" 2>/dev/null || true
      dest="$staging"
    fi
  fi

  local native_dest
  native_dest="$(to_native_path "$dest")"
  if [[ "$native_dest" == *,* ]]; then
    native_dest="$(to_native_path "$staging")"
  fi
  printf '%s\n' "$native_dest"
}

rustc_supports_discard_ld_script() {
  local ld_script="$1"
  local probe_dir
  probe_dir=$(mktemp -d "${tmp_dir}/probe.XXXXXX") || return 1
  local probe_out="${probe_dir}/probe"
  local rc=1
  if probe_link_arg "-Wl,-T,${ld_script}" "$(to_native_path "$probe_out")"; then
    rc=0
    if command -v readelf >/dev/null 2>&1; then
      local sections
      sections="$(readelf -SW "$probe_out" 2>/dev/null || true)"
      if [ -n "$sections" ]; then
        if ! printf '%s\n' "$sections" | grep -Eq '\[ *[0-9]+\] +\.text[[:space:]]'; then
          rc=1
        elif printf '%s\n' "$sections" | grep -Eq '\[ *[0-9]+\] +\.eh_frame([[:space:]]|[._]|$)'; then
          rc=1
        fi
      fi
    fi
  fi
  rm -rf "$probe_dir"
  return "$rc"
}

is_elf_file() {
  local path="$1"
  local magic
  magic="$(od -An -tx1 -N4 -- "$path" 2>/dev/null | tr -d '[:space:]' || true)"
  [ "$magic" = "7f454c46" ]
}

select_objcopy() {
  if [ -n "$target_triple" ] && [ -n "$host_triple" ] && [ "$target_triple" != "$host_triple" ]; then
    if command -v llvm-objcopy >/dev/null 2>&1; then
      command -v llvm-objcopy
      return 0
    fi
    if command -v "${target_triple}-objcopy" >/dev/null 2>&1; then
      command -v "${target_triple}-objcopy"
      return 0
    fi
    if command -v objcopy >/dev/null 2>&1; then
      command -v objcopy
      return 0
    fi
    return 1
  fi
  # Native ELF: prefer GNU objcopy because it compacts a trailing PT_LOAD
  # segment when removing .eh_frame, whereas llvm-objcopy keeps the original
  # segment FileSiz as zero-filled padding.
  if command -v objcopy >/dev/null 2>&1; then
    command -v objcopy
    return 0
  fi
  if command -v llvm-objcopy >/dev/null 2>&1; then
    command -v llvm-objcopy
    return 0
  fi
  return 1
}

strip_elf_sections() {
  local exe="$1"
  local tool="$2"
  local staged="${exe}.lean-strip.$$"
  active_strip_tmp="$staged"
  rm -f "$staged"
  if ! "$tool" \
    --remove-section=.eh_frame \
    --remove-section=.eh_frame_hdr \
    --remove-section=.comment \
    "$exe" "$staged" >/dev/null 2>&1 || [ ! -s "$staged" ]; then
    printf 'release-lean: warning: %s failed to strip .eh_frame/.comment from %s; leaving binary unchanged\n' "$tool" "$exe" >&2
    rm -f "$staged" 2>/dev/null || true
    active_strip_tmp=""
    return 1
  fi
  local mode=""
  if chmod --reference="$exe" "$staged" >/dev/null 2>&1; then
    :
  elif mode="$(stat -c '%a' "$exe" 2>/dev/null || stat -f '%Lp' "$exe" 2>/dev/null)" && [ -n "$mode" ] && chmod "$mode" "$staged" >/dev/null 2>&1; then
    :
  else
    printf 'release-lean: warning: failed to restore permissions on staged copy of %s; leaving binary unchanged\n' "$exe" >&2
    rm -f "$staged" 2>/dev/null || true
    active_strip_tmp=""
    return 1
  fi
  if ! mv -f "$staged" "$exe" 2>/dev/null; then
    printf 'release-lean: warning: failed to replace %s with stripped copy; leaving binary unchanged\n' "$exe" >&2
    rm -f "$staged" 2>/dev/null || true
    active_strip_tmp=""
    return 1
  fi
  active_strip_tmp=""
  return 0
}

tmp_dir=$(mktemp -d)
discard_ld_applied=0

if [ "$keep_eh_frame" -eq 0 ] && rustc_supports_no_unwind_tables; then
  lean_flags+=(-C force-unwind-tables=no)
fi

case "$platform_id" in
  *-linux-*|Linux|linux)
    lean_flags+=(-C link-arg=-Wl,--gc-sections)
    if rustc_supports_link_arg "-Wl,--icf=all"; then
      lean_flags+=(-C link-arg=-Wl,--icf=all)
    fi
    if rustc_supports_link_arg "-Wl,-z,pack-relative-relocs"; then
      lean_flags+=(-C link-arg=-Wl,-z,pack-relative-relocs)
    fi
    if [ "$keep_eh_frame" -eq 0 ]; then
      lean_flags+=(-C link-arg=-Wl,--no-eh-frame-hdr)
      ld_script="$(prepare_discard_ld_script || true)"
      if [ -n "$ld_script" ] && [[ "$ld_script" != *,* ]] && rustc_supports_discard_ld_script "$ld_script"; then
        lean_flags+=(-C "link-arg=-Wl,-T,${ld_script}")
        discard_ld_applied=1
      fi
    fi
    ;;
  *-apple-*|Darwin|darwin)
    lean_flags+=(-C link-arg=-Wl,-dead_strip)
    if [ "$is_macos_target" -eq 1 ] && [ "$keep_eh_frame" -eq 0 ] && [ "$has_lib" -eq 0 ] && [ "$has_hot_feature" -eq 0 ]; then
      if rustc_supports_link_arg "-Wl,-no_exported_symbols"; then
        lean_flags+=(-C link-arg=-Wl,-no_exported_symbols)
      fi
      if rustc_supports_link_arg "-Wl,-x"; then
        lean_flags+=(-C link-arg=-Wl,-x)
      fi
    fi
    ;;
  *-windows-*|MINGW*|MSYS*|CYGWIN*|Windows_NT)
    ;;
esac

need_post_strip=0
if [ "$is_linux_target" -eq 1 ] && [ "$keep_eh_frame" -eq 0 ] && [ "$discard_ld_applied" -eq 0 ]; then
  need_post_strip=1
fi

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
    if [ "${#existing_flags[@]}" -gt 0 ]; then
      append_encoded "${existing_flags[@]}"
    fi
    append_encoded "${lean_flags[@]}"
  fi
fi

run_cargo() {
  local cmd=("$cargo_bin" build --profile release-lean)
  if [ "${#cargo_extra_args[@]}" -gt 0 ]; then
    cmd+=("${cargo_extra_args[@]}")
  fi
  cmd+=("$@")
  if [ "$set_encoded_rustflags" -eq 1 ]; then
    CARGO_ENCODED_RUSTFLAGS="$encoded_rustflags" "${cmd[@]}"
  else
    "${cmd[@]}"
  fi
}

if [ "$has_message_format" -eq 1 ]; then
  if [ "$need_post_strip" -eq 1 ]; then
    printf 'release-lean: warning: skipping post-link .eh_frame strip because --message-format overrides artifact discovery; pass --keep-eh-frame to silence\n' >&2
  fi
  run_cargo "${cargo_args[@]}"
  exit 0
fi

json_log="${tmp_dir}/cargo-messages.jsonl"
exe_list="${tmp_dir}/executables.txt"
run_cargo --message-format=json-render-diagnostics "${cargo_args[@]}" > "$json_log"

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

objcopy_bin=""
if [ "$need_post_strip" -eq 1 ]; then
  objcopy_bin="$(select_objcopy || true)"
  if [ -z "$objcopy_bin" ]; then
    printf 'release-lean: warning: linker rejected the .eh_frame discard script and neither objcopy nor llvm-objcopy was found; skipping .eh_frame/.comment strip\n' >&2
  fi
fi

printed=0
while IFS= read -r exe || [ -n "$exe" ]; do
  exe="${exe%$'\r'}"
  [ -n "$exe" ] || continue
  if [ -f "$exe" ]; then
    if [ "$need_post_strip" -eq 1 ] && [ -n "$objcopy_bin" ] && is_elf_file "$exe"; then
      strip_elf_sections "$exe" "$objcopy_bin" || true
    fi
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
