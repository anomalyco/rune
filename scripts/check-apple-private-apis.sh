#!/usr/bin/env bash
# Audit compiled, non-test Apple production binaries, static libraries, and .rlib archives for
# non-public Apple API symbols and resource paths that must remain absent in default builds
# (with `apple-private-apis`, `macos-backdrop`, and `macos-background-cursor` disabled).
#
# Usage:
#   scripts/check-apple-private-apis.sh <artifact> [artifact ...]
#
# Environment overrides (defaults shown):
#   NM              Symbol-table tool (rustc's `llvm-nm` if installed, else `nm`; runs `-u`, `-j`).
#   STRINGS=strings Printable-string extractor (runs `strings -a`).
#   AR=ar           Archive extractor used for `.rlib` inputs (scans `.o` members, skipping `lib.rmeta`).
#
# Do not pass test executables: integration and unit tests intentionally embed these literals in
# source-gate assertions.
set -euo pipefail

usage() {
  sed -n '2,15p' "$0" | sed 's/^# \{0,1\}//'
}

die() {
  echo "check-apple-private-apis: $*" >&2
  exit 2
}

ARTIFACTS=()
while [ "$#" -gt 0 ]; do
  case "$1" in
    -h|--help)
      usage
      exit 0
      ;;
    --)
      shift
      while [ "$#" -gt 0 ]; do
        ARTIFACTS+=("$1")
        shift
      done
      break
      ;;
    -*)
      die "unknown option: $1 (pass --help for usage)"
      ;;
    *)
      ARTIFACTS+=("$1")
      ;;
  esac
  shift
done

if [ "${#ARTIFACTS[@]}" -eq 0 ]; then
  usage >&2
  exit 2
fi

resolve_default_nm() {
  if command -v rustc >/dev/null 2>&1; then
    local sysroot host candidate
    sysroot="$(rustc --print sysroot 2>/dev/null || true)"
    host="$(rustc -vV 2>/dev/null | awk '/^host:/{print $2}' || true)"
    sysroot="${sysroot%$'\r'}"
    host="${host%$'\r'}"
    if [ -n "$sysroot" ] && [ -n "$host" ]; then
      candidate="$sysroot/lib/rustlib/$host/bin/llvm-nm"
      if [ -f "$candidate" ] && [ -x "$candidate" ]; then
        printf '%s\n' "$candidate"
        return 0
      fi
    fi
  fi
  printf '%s\n' "nm"
}

if [ -n "${NM:-}" ]; then
  NM_BIN="$NM"
else
  NM_BIN="$(resolve_default_nm)"
fi
STRINGS_BIN="${STRINGS:-strings}"
AR_BIN="${AR:-ar}"

command -v "$NM_BIN" >/dev/null 2>&1 || die "required tool not found: $NM_BIN"
command -v "$STRINGS_BIN" >/dev/null 2>&1 || die "required tool not found: $STRINGS_BIN"

resolve_cmd() {
  local resolved
  resolved="$(command -v "$1")" || return 1
  case "$resolved" in
    /*) printf '%s\n' "$resolved" ;;
    *) printf '%s/%s\n' "$(pwd)" "$resolved" ;;
  esac
}

DENY_PATTERNS=(
  # Private NSCursor selectors (rune-window; gated behind apple-private-apis)
  "_windowResize"
  "_helpCursor"
  "_zoomInCursor"
  "_zoomOutCursor"
  "busyButClickableCursor"
  # Private CoreGraphics window blur (rune-window; gated behind apple-private-apis)
  "CGSMainConnectionID"
  "CGSSetWindowBackgroundBlurRadius"
  # Private NSView keyboard hook (rune-window; gated behind apple-private-apis)
  "_wantsKeyDownForEvent:"
  # Unexposed system ICU break-iterator library and symbols (rune-text; gated behind apple-private-apis)
  "libicucore"
  "ubrk_"
  # Private HIServices framework paths (avoid matching unrelated public framework metadata)
  "HIServices.framework/Versions/A/Resources/cursors"
  "HIServices.framework/Versions/A/Frameworks"
  # Existing opt-in macOS private APIs (macos-backdrop and macos-background-cursor)
  "CABackdropLayer"
  "CAFilter"
  "CGSSetConnectionProperty"
  "_CGSDefaultConnection"
  # Private XPC SPI (rune-update / rune-update-helper must use xpc_connection_set_peer_code_signing_requirement)
  "xpc_connection_get_audit_token"
)

PIDS=()
TMP_DIR="$(mktemp -d "${TMPDIR:-/tmp}/rune-apple-api-audit.XXXXXX")"
cleanup() {
  local pid
  if [ "${#PIDS[@]}" -gt 0 ]; then
    for pid in "${PIDS[@]}"; do
      if [ -n "$pid" ]; then
        kill "$pid" 2>/dev/null || true
      fi
    done
    wait 2>/dev/null || true
  fi
  rm -rf "$TMP_DIR"
}
trap cleanup EXIT

PATTERNS_FILE="$TMP_DIR/patterns.txt"
printf '%s\n' "${DENY_PATTERNS[@]}" >"$PATTERNS_FILE"

detect_cpus() {
  local cpus=""
  if command -v sysctl >/dev/null 2>&1; then
    cpus="$(sysctl -n hw.ncpu 2>/dev/null || true)"
    cpus="${cpus%$'\r'}"
  fi
  case "$cpus" in
    ''|*[!0-9]*|0)
      if command -v nproc >/dev/null 2>&1; then
        cpus="$(nproc 2>/dev/null || true)"
        cpus="${cpus%$'\r'}"
      fi
      ;;
  esac
  case "$cpus" in
    ''|*[!0-9]*|0) cpus=4 ;;
  esac
  printf '%s\n' "$cpus"
}

report_matches() {
  local artifact="$1"
  local tool_label="$2"
  local matches_file="$3"
  local hit_patterns=""
  local pat

  for pat in "${DENY_PATTERNS[@]}"; do
    if LC_ALL=C grep -a -F -q -- "$pat" "$matches_file"; then
      if [ -n "$hit_patterns" ]; then
        hit_patterns="$hit_patterns, $pat"
      else
        hit_patterns="$pat"
      fi
    fi
  done
  echo "FAIL: $artifact ($tool_label) matched forbidden Apple private API token(s): $hit_patterns" >&2
  LC_ALL=C sort -u "$matches_file" | awk '
    NR <= 20 { print "  " $0 }
    END { if (NR > 20) printf "  ... (%d more unique lines)\n", NR - 20 }
  ' >&2
}

run_tool_pass() {
  local tool_bin="$1"
  local tool_flag="$2"
  local matches_file="$3"
  local err_file="$4"
  local status_file="$5"
  shift 5

  local pipe_rc=()
  set +e
  "$tool_bin" "$tool_flag" "$@" 2>"$err_file" \
    | LC_ALL=C grep -a -F -f "$PATTERNS_FILE" >"$matches_file"
  pipe_rc=("${PIPESTATUS[@]}")
  set -e
  printf '%s %s\n' "${pipe_rc[0]}" "${pipe_rc[1]}" >"$status_file"
}

report_tool_pass() {
  local artifact="$1"
  local tool_bin="$2"
  local tool_flag="$3"
  local tool_label="$4"
  local ignore_unsupported_opt="$5"
  local matches_file="$6"
  local err_file="$7"
  local status_file="$8"
  local wait_rc="$9"

  local prod_rc=""
  local grep_rc=""
  if [ -f "$status_file" ]; then
    read -r prod_rc grep_rc <"$status_file" || true
  fi
  case "$prod_rc" in
    ''|*[!0-9]*) prod_rc=1 ;;
  esac
  case "$grep_rc" in
    ''|*[!0-9]*) grep_rc=2 ;;
  esac

  if [ "$prod_rc" -ne 0 ]; then
    if [ "$prod_rc" -eq 141 ] && [ "$grep_rc" -gt 1 ]; then
      die "grep failed while scanning $tool_label output for $artifact"
    fi
    if [ "$ignore_unsupported_opt" -eq 1 ] \
      && [ -f "$err_file" ] \
      && grep -qiE 'invalid option|unrecognized option|unknown option|illegal option' "$err_file"; then
      : # `nm -j` is unavailable on this toolchain; `nm -u` still audited undefined symbols.
      return 0
    fi
    echo "FAIL: $tool_bin $tool_flag failed on $artifact:" >&2
    if [ -s "$err_file" ]; then
      cat "$err_file" >&2
    fi
    return 1
  fi

  if [ "$grep_rc" -gt 1 ]; then
    die "grep failed while scanning $tool_label output for $artifact"
  fi
  if [ "$wait_rc" -ne 0 ]; then
    echo "FAIL: $tool_bin $tool_flag worker failed (exit $wait_rc) on $artifact" >&2
    return 1
  fi
  if [ "$grep_rc" -eq 0 ]; then
    report_matches "$artifact" "$tool_label" "$matches_file"
    return 1
  fi
  return 0
}

audit_objects() {
  local artifact="$1"
  local art_dir="$2"
  shift 2

  local nm_u_matches="$art_dir/nm-u.matches"
  local nm_u_err="$art_dir/nm-u.err"
  local nm_u_status="$art_dir/nm-u.status"
  local nm_j_matches="$art_dir/nm-j.matches"
  local nm_j_err="$art_dir/nm-j.err"
  local nm_j_status="$art_dir/nm-j.status"
  local str_matches="$art_dir/strings.matches"
  local str_err="$art_dir/strings.err"
  local str_status="$art_dir/strings.status"
  local pid_nm_u="" pid_nm_j="" pid_str=""
  local w_nm_u=0 w_nm_j=0 w_str=0
  local ok=0 rc=0 p

  # Run the three independent passes concurrently and stream straight into grep
  # to avoid writing multi-hundred-MB raw symbol/string dumps to disk.
  run_tool_pass "$NM_BIN" -u "$nm_u_matches" "$nm_u_err" "$nm_u_status" "$@" &
  pid_nm_u="$!"
  run_tool_pass "$NM_BIN" -j "$nm_j_matches" "$nm_j_err" "$nm_j_status" "$@" &
  pid_nm_j="$!"
  run_tool_pass "$STRINGS_BIN" -a "$str_matches" "$str_err" "$str_status" "$@" &
  pid_str="$!"

  trap 'for p in ${pid_nm_u:+"$pid_nm_u"} ${pid_nm_j:+"$pid_nm_j"} ${pid_str:+"$pid_str"}; do kill "$p" 2>/dev/null || true; done; exit 143' TERM
  wait "$pid_nm_u" || w_nm_u=$?
  pid_nm_u=""
  wait "$pid_nm_j" || w_nm_j=$?
  pid_nm_j=""
  wait "$pid_str" || w_str=$?
  pid_str=""
  trap - TERM

  report_tool_pass "$artifact" "$NM_BIN" -u "nm -u" 0 "$nm_u_matches" "$nm_u_err" "$nm_u_status" "$w_nm_u" || rc=$?
  if [ "$rc" -ne 0 ]; then ok=1; fi

  rc=0
  report_tool_pass "$artifact" "$NM_BIN" -j "nm -j" 1 "$nm_j_matches" "$nm_j_err" "$nm_j_status" "$w_nm_j" || rc=$?
  if [ "$rc" -ne 0 ]; then ok=1; fi

  rc=0
  report_tool_pass "$artifact" "$STRINGS_BIN" -a "strings -a" 0 "$str_matches" "$str_err" "$str_status" "$w_str" || rc=$?
  if [ "$rc" -ne 0 ]; then ok=1; fi

  return "$ok"
}

audit_artifact() {
  local artifact="$1"
  local art_dir="$2"
  local safe_path="$artifact"
  local rc=0

  case "$safe_path" in
    -*) safe_path="./$safe_path" ;;
  esac

  if [ ! -f "$safe_path" ]; then
    echo "FAIL: artifact not found or not a regular file: $artifact" >&2
    return 1
  fi

  case "$artifact" in
    *.rlib)
      local abs_path ar_members ar_err ar_objs_sorted ar_objs_dups extract_dir obj
      local objs=()
      if [ -z "$AR_CMD" ]; then
        die "required tool not found for .rlib inspection: $AR_BIN"
      fi
      abs_path="$(cd "$(dirname "$safe_path")" && pwd)/$(basename "$safe_path")"
      ar_members="$art_dir/ar-members.txt"
      ar_err="$art_dir/ar.err"
      if ! "$AR_CMD" t "$abs_path" >"$ar_members" 2>"$ar_err"; then
        echo "FAIL: $AR_BIN t failed on $artifact:" >&2
        cat "$ar_err" >&2
        return 1
      fi
      ar_objs_sorted="$art_dir/ar-objs-sorted.txt"
      ar_objs_dups="$art_dir/ar-objs-dups.txt"
      LC_ALL=C awk '{ sub(/\r$/, ""); sub(/^.*\//, ""); if (/\.o$/) print }' "$ar_members" \
        | LC_ALL=C sort >"$ar_objs_sorted"
      LC_ALL=C uniq -d "$ar_objs_sorted" >"$ar_objs_dups"
      if [ -s "$ar_objs_dups" ]; then
        echo "FAIL: $artifact (.rlib) contains duplicate .o member basename(s) (refusing to overwrite during $AR_BIN x):" >&2
        sed 's/^/  /' "$ar_objs_dups" >&2
        return 1
      fi
      extract_dir="$art_dir/rlib"
      mkdir -p "$extract_dir"
      if ! (cd "$extract_dir" && "$AR_CMD" x "$abs_path") 2>"$ar_err"; then
        echo "FAIL: $AR_BIN x failed on $artifact:" >&2
        cat "$ar_err" >&2
        rm -rf "$extract_dir"
        return 1
      fi
      while IFS= read -r obj; do
        [ -n "$obj" ] && objs+=("$obj")
      done < <(find "$extract_dir" -type f -name '*.o' | LC_ALL=C sort)
      if [ "${#objs[@]}" -eq 0 ]; then
        echo "FAIL: $artifact (.rlib) contained no .o object members" >&2
        rm -rf "$extract_dir"
        return 1
      fi
      audit_objects "$artifact" "$art_dir" "${objs[@]}" || rc=$?
      rm -rf "$extract_dir"
      if [ "$rc" -eq 0 ]; then
        echo "OK: $artifact (${#objs[@]} object(s), nm + strings)"
      fi
      return "$rc"
      ;;
    *)
      audit_objects "$artifact" "$art_dir" "$safe_path" || rc=$?
      if [ "$rc" -eq 0 ]; then
        echo "OK: $artifact (nm + strings)"
      fi
      return "$rc"
      ;;
  esac
}

# Resolve `ar` once upfront only when an existing `.rlib` is queued; missing
# `ar` is still reported by the worker in deterministic artifact order.
AR_CMD=""
for artifact in "${ARTIFACTS[@]}"; do
  case "$artifact" in
    *.rlib)
      safe_path="$artifact"
      case "$safe_path" in
        -*) safe_path="./$safe_path" ;;
      esac
      if [ -f "$safe_path" ]; then
        AR_CMD="$(resolve_cmd "$AR_BIN" 2>/dev/null || true)"
        break
      fi
      ;;
  esac
done

MAX_JOBS="$(detect_cpus)"
if [ "$MAX_JOBS" -gt 4 ]; then
  MAX_JOBS=4
fi

failures=0
checked=0
fatal=0

collect_artifact() {
  local slot="$1"
  local art_dir="$TMP_DIR/art-$slot"
  local rc=0

  wait "${PIDS[$slot]}" || rc=$?
  PIDS[$slot]=""

  if [ -s "$art_dir/report.out" ]; then
    cat "$art_dir/report.out"
  fi
  if [ -s "$art_dir/report.err" ]; then
    cat "$art_dir/report.err" >&2
  fi
  rm -rf "$art_dir"

  if [ "$rc" -eq 0 ]; then
    checked=$((checked + 1))
  elif [ "$rc" -eq 2 ]; then
    fatal=1
  else
    failures=$((failures + 1))
  fi
}

# Bounded FIFO sliding window (macOS bash 3.2 lacks `wait -n`); reports are
# collected and emitted in exact input order without interleaved output.
next_wait=1
idx=0
for artifact in "${ARTIFACTS[@]}"; do
  idx=$((idx + 1))
  if [ "$((idx - next_wait))" -ge "$MAX_JOBS" ]; then
    collect_artifact "$next_wait"
    next_wait=$((next_wait + 1))
    if [ "$fatal" -ne 0 ]; then
      break
    fi
  fi

  art_dir="$TMP_DIR/art-$idx"
  mkdir -p "$art_dir"
  (
    trap - EXIT
    audit_artifact "$artifact" "$art_dir"
  ) >"$art_dir/report.out" 2>"$art_dir/report.err" &
  PIDS[$idx]="$!"
done

if [ "$fatal" -eq 0 ]; then
  while [ "$next_wait" -le "$idx" ]; do
    collect_artifact "$next_wait"
    next_wait=$((next_wait + 1))
    if [ "$fatal" -ne 0 ]; then
      break
    fi
  done
fi

if [ "$fatal" -ne 0 ]; then
  exit 2
fi

if [ "$failures" -ne 0 ]; then
  echo "check-apple-private-apis: $failures failure(s) across ${#ARTIFACTS[@]} artifact(s)" >&2
  exit 1
fi

echo "check-apple-private-apis: passed ($checked artifact(s) clean)"
