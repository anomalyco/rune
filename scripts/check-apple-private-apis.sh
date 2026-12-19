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
)

TMP_DIR="$(mktemp -d "${TMPDIR:-/tmp}/rune-apple-api-audit.XXXXXX")"
cleanup() {
  rm -rf "$TMP_DIR"
}
trap cleanup EXIT

PATTERNS_FILE="$TMP_DIR/patterns.txt"
printf '%s\n' "${DENY_PATTERNS[@]}" >"$PATTERNS_FILE"

scan_output() {
  local artifact="$1"
  local tool_label="$2"
  local out_file="$3"
  local matches_file="$TMP_DIR/matches.txt"
  local rc=0

  LC_ALL=C grep -a -F -f "$PATTERNS_FILE" "$out_file" >"$matches_file" || rc=$?
  if [ "$rc" -eq 2 ]; then
    die "grep failed while scanning $tool_label output for $artifact"
  fi
  if [ "$rc" -eq 0 ]; then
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
    return 1
  fi
  return 0
}

audit_objects() {
  local artifact="$1"
  shift
  local nm_u_out="$TMP_DIR/nm-u.out"
  local nm_u_err="$TMP_DIR/nm-u.err"
  local nm_j_out="$TMP_DIR/nm-j.out"
  local nm_j_err="$TMP_DIR/nm-j.err"
  local str_out="$TMP_DIR/strings.out"
  local str_err="$TMP_DIR/strings.err"
  local ok=0

  if ! "$NM_BIN" -u "$@" >"$nm_u_out" 2>"$nm_u_err"; then
    echo "FAIL: $NM_BIN -u failed on $artifact:" >&2
    cat "$nm_u_err" >&2
    ok=1
  elif ! scan_output "$artifact" "nm -u" "$nm_u_out"; then
    ok=1
  fi

  if "$NM_BIN" -j "$@" >"$nm_j_out" 2>"$nm_j_err"; then
    if ! scan_output "$artifact" "nm -j" "$nm_j_out"; then
      ok=1
    fi
  elif grep -qiE 'invalid option|unrecognized option|unknown option|illegal option' "$nm_j_err"; then
    : # `nm -j` is unavailable on this toolchain; `nm -u` still audited undefined symbols.
  else
    echo "FAIL: $NM_BIN -j failed on $artifact:" >&2
    cat "$nm_j_err" >&2
    ok=1
  fi

  if ! "$STRINGS_BIN" -a "$@" >"$str_out" 2>"$str_err"; then
    echo "FAIL: $STRINGS_BIN -a failed on $artifact:" >&2
    cat "$str_err" >&2
    ok=1
  elif ! scan_output "$artifact" "strings -a" "$str_out"; then
    ok=1
  fi

  return "$ok"
}

failures=0
checked=0
idx=0
AR_CMD=""

for artifact in "${ARTIFACTS[@]}"; do
  idx=$((idx + 1))
  safe_path="$artifact"
  case "$safe_path" in
    -*) safe_path="./$safe_path" ;;
  esac

  if [ ! -f "$safe_path" ]; then
    echo "FAIL: artifact not found or not a regular file: $artifact" >&2
    failures=$((failures + 1))
    continue
  fi

  case "$artifact" in
    *.rlib)
      if [ -z "$AR_CMD" ]; then
        AR_CMD="$(resolve_cmd "$AR_BIN")" || die "required tool not found for .rlib inspection: $AR_BIN"
      fi
      abs_path="$(cd "$(dirname "$safe_path")" && pwd)/$(basename "$safe_path")"
      ar_members="$TMP_DIR/ar-members.txt"
      if ! "$AR_CMD" t "$abs_path" >"$ar_members" 2>"$TMP_DIR/ar.err"; then
        echo "FAIL: $AR_BIN t failed on $artifact:" >&2
        cat "$TMP_DIR/ar.err" >&2
        failures=$((failures + 1))
        continue
      fi
      ar_objs_sorted="$TMP_DIR/ar-objs-sorted.txt"
      ar_objs_dups="$TMP_DIR/ar-objs-dups.txt"
      LC_ALL=C awk '{ sub(/\r$/, ""); sub(/^.*\//, ""); if (/\.o$/) print }' "$ar_members" \
        | LC_ALL=C sort >"$ar_objs_sorted"
      LC_ALL=C uniq -d "$ar_objs_sorted" >"$ar_objs_dups"
      if [ -s "$ar_objs_dups" ]; then
        echo "FAIL: $artifact (.rlib) contains duplicate .o member basename(s) (refusing to overwrite during $AR_BIN x):" >&2
        sed 's/^/  /' "$ar_objs_dups" >&2
        failures=$((failures + 1))
        continue
      fi
      extract_dir="$TMP_DIR/rlib-$idx"
      mkdir -p "$extract_dir"
      if ! (cd "$extract_dir" && "$AR_CMD" x "$abs_path") 2>"$TMP_DIR/ar.err"; then
        echo "FAIL: $AR_BIN x failed on $artifact:" >&2
        cat "$TMP_DIR/ar.err" >&2
        failures=$((failures + 1))
        rm -rf "$extract_dir"
        continue
      fi
      objs=()
      while IFS= read -r obj; do
        [ -n "$obj" ] && objs+=("$obj")
      done < <(find "$extract_dir" -type f -name '*.o' | LC_ALL=C sort)
      if [ "${#objs[@]}" -eq 0 ]; then
        echo "FAIL: $artifact (.rlib) contained no .o object members" >&2
        failures=$((failures + 1))
        rm -rf "$extract_dir"
        continue
      fi
      if audit_objects "$artifact" "${objs[@]}"; then
        echo "OK: $artifact (${#objs[@]} object(s), nm + strings)"
      else
        failures=$((failures + 1))
      fi
      rm -rf "$extract_dir"
      ;;
    *)
      if audit_objects "$artifact" "$safe_path"; then
        echo "OK: $artifact (nm + strings)"
      else
        failures=$((failures + 1))
      fi
      ;;
  esac
  checked=$((checked + 1))
done

if [ "$failures" -ne 0 ]; then
  echo "check-apple-private-apis: $failures failure(s) across ${#ARTIFACTS[@]} artifact(s)" >&2
  exit 1
fi

echo "check-apple-private-apis: passed ($checked artifact(s) clean)"
