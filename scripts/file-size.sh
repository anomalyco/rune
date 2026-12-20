#!/usr/bin/env bash
# Checks Rust file sizes. Counts non-test lines per tracked .rs file under crates/ and examples/
# (inline #[cfg(test)] items are excluded; test-only files are measured separately).
#   warn  > 800 non-test lines       error > 1500 non-test lines unless listed in
#   warn  > 1000 lines in a test file or inline test module   scripts/file-size-exceptions.txt ("<path> <ceiling>")
# Also runs scripts/folder-shape.sh (prefix families and folder breadth); its errors and warnings are
# added to the summary line, and --update-exceptions refreshes both exception lists.
# Usage: scripts/file-size.sh [--warn-only] [--update-exceptions [--allow-raise]]
set -euo pipefail
cd "$(git rev-parse --show-toplevel)"

SOFT=800 HARD=1500 TESTCAP=1000
EXC=scripts/file-size-exceptions.txt
warn_only=0 update=0 raise=0
for a in "$@"; do
  case "$a" in
    --warn-only) warn_only=1 ;;
    --update-exceptions) update=1 ;;
    --allow-raise) raise=1 ;;
    *) echo "unknown option: $a" >&2; exit 2 ;;
  esac
done

measure() {
  git ls-files -z 'crates/*.rs' 'examples/*.rs' | xargs -0 awk '
    function reset() { prod = 0; test = 0; st = 0; depth = 0; maxtest = 0; cur = 0 }
    function clean(s) {
      gsub(/\\./, "", s); gsub(/"[^"]*"/, "", s); gsub(/\047.\047/, "", s)
      sub(/\/\/.*/, "", s)
      return s
    }
    function braces(s,   t, o, c) {
      t = s; o = gsub(/\{/, "", t); t = s; c = gsub(/\}/, "", t)
      return o - c
    }
    function strip_attrs(s,   i, n, ch, bd) {
      while (1) {
        sub(/^[ \t]+/, "", s)
        n = length(s)
        if (n < 2 || substr(s, 1, 2) != "#[") break
        bd = 1
        for (i = 3; i <= n && bd > 0; i++) {
          ch = substr(s, i, 1)
          if (ch == "[") bd++
          else if (ch == "]") bd--
        }
        if (bd > 0 || i > n) return ""
        s = substr(s, i)
      }
      return s
    }
    function flush() {
      if (name != "") {
        if (cur > maxtest) maxtest = cur
        printf "%d\t%d\t%d\t%s\n", prod, test, maxtest, name
      }
    }
    FNR == 1 { flush(); reset(); name = FILENAME
      testfile = (FILENAME ~ /(^|\/)tests?\.rs$/ || FILENAME ~ /_tests\.rs$/ || FILENAME ~ /(^|\/)tests\//) }
    {
      if (testfile) { test++; cur++; next }
      if (st == 0) {
        if ($0 ~ /^[ \t]*#\[cfg\(test\)\]/) { st = 1; cur = 0 }
        else { prod++; next }
      }
      test++; cur++
      if (st == 1) {                      # attribute seen, find the item head
        rest = strip_attrs(clean($0))
        if (rest == "") next
        d = braces(rest)
        if (d > 0 || rest ~ /\{/) { depth = d; st = (depth > 0) ? 2 : 0 }
        else if (rest ~ /;[ \t]*$/) st = 0
        if (st == 0) { if (cur > maxtest) maxtest = cur; cur = 0 }
        next
      }
      depth += braces(clean($0))
      if (depth <= 0) { st = 0; if (cur > maxtest) maxtest = cur; cur = 0 }
    }
    END { flush() }'
}

rows=$(measure)
ceil_of() {
  [ -f "$EXC" ] || return 0
  EXC_KEY="$1" awk '
    { sub(/\r$/, "") }
    /^[ \t]*#/ || /^[ \t]*$/ { next }
    {
      line = $0
      sub(/[ \t]+$/, "", line)
      if (!match(line, /[ \t]+[0-9]+$/)) next
      ceil = substr(line, RSTART, RLENGTH)
      sub(/^[ \t]+/, "", ceil)
      path = substr(line, 1, RSTART - 1)
      if (path == ENVIRON["EXC_KEY"]) {
        print ceil
        exit
      }
    }
  ' "$EXC"
}

errors=0 warns=0 oversoft=0 overhard=0
out=$(mktemp); tmp=""; trap 'rm -f "$out" "${tmp:-}"' EXIT
ann() { [ "${GITHUB_ACTIONS:-}" = true ] && echo "::$1 file=$2::$3" || true; }

if [ -n "$rows" ]; then
while IFS=$'\t' read -r prod test maxtest p; do
  p=${p%$'\r'}
  if [ "$prod" -eq 0 ] && [ "$test" -gt 0 ] && [ "$maxtest" -eq "$test" ] && [ "$test" -gt "$TESTCAP" ]; then
    # test-only file
    warns=$((warns + 1))
    printf '%6d  %-6s %s\n' "$test" "tests" "$p" >> "$out"
    ann warning "$p" "test file has $test lines (limit $TESTCAP)"
    continue
  fi
  if [ "$maxtest" -gt "$TESTCAP" ]; then
    warns=$((warns + 1))
    printf '%6d  %-6s %s\n' "$maxtest" "tests" "$p" >> "$out"
    ann warning "$p" "inline test module has $maxtest lines (limit $TESTCAP)"
  fi
  [ "$prod" -gt "$SOFT" ] || continue
  oversoft=$((oversoft + 1))
  if [ "$prod" -gt "$HARD" ]; then
    overhard=$((overhard + 1))
    limit=$(ceil_of "$p"); limit=${limit:-$HARD}
    if [ "$prod" -gt "$limit" ]; then
      errors=$((errors + 1))
      printf '%6d  %-6s %s (limit %d)\n' "$prod" "ERROR" "$p" "$limit" >> "$out"
      ann error "$p" "$prod non-test lines, limit $limit; split a module out before adding more"
    else
      warns=$((warns + 1))
      printf '%6d  %-6s %s (exception, ceiling %d)\n' "$prod" "warn" "$p" "$limit" >> "$out"
      ann warning "$p" "$prod non-test lines (exception ceiling $limit, soft limit $SOFT)"
    fi
  else
    warns=$((warns + 1))
    printf '%6d  %-6s %s\n' "$prod" "warn" "$p" >> "$out"
    ann warning "$p" "$prod non-test lines (soft limit $SOFT)"
  fi
done <<< "$rows"
fi

sort -rn "$out"
shape_args=()
[ "$update" -eq 1 ] && shape_args+=(--update-exceptions)
[ "$raise" -eq 1 ] && shape_args+=(--allow-raise)
shape_out=$(bash scripts/folder-shape.sh ${shape_args[@]+"${shape_args[@]}"} --warn-only)
if [ "$update" -eq 0 ]; then
  printf '%s\n' "$shape_out"
  shape_sum=$(printf '%s\n' "$shape_out" | tail -1)
  errors=$((errors + $(sed -n 's/.*errors: \([0-9]*\),.*/\1/p' <<< "$shape_sum")))
  warns=$((warns + $(sed -n 's/.*warnings: \([0-9]*\)$/\1/p' <<< "$shape_sum")))
else
  printf '%s\n' "$shape_out"
fi
echo "over $SOFT: $oversoft, over $HARD: $overhard, errors: $errors, warnings: $warns"

if [ "$update" -eq 1 ]; then
  tmp=$(mktemp)
  {
    echo "# <path> <ceiling>: non-test line ceilings for files above $HARD. Ceilings only go down."
    echo "# Refresh with scripts/file-size.sh --update-exceptions."
    if [ -n "$rows" ]; then
      while IFS=$'\t' read -r prod _ _ p; do
        p=${p%$'\r'}
        [ "$prod" -gt "$HARD" ] || continue
        old=$(ceil_of "$p")
        if [ -z "$old" ]; then
          if [ "$raise" -eq 1 ]; then printf '%s %d\n' "$p" "$prod"; else echo "not listing new oversized file $p ($prod); use --allow-raise" >&2; fi
        elif [ "$prod" -gt "$old" ] && [ "$raise" -eq 0 ]; then
          printf '%s %d\n' "$p" "$old"
        else
          printf '%s %d\n' "$p" "$prod"
        fi
      done <<< "$rows" | LC_ALL=C sort
    fi
  } > "$tmp"
  mv "$tmp" "$EXC"
  tmp=""
  entries=$(awk '/^[ \t]*#/ || /^[ \t]*$/ { next } { c++ } END { print c + 0 }' "$EXC")
  echo "wrote $EXC ($entries entries)"
  exit 0
fi

[ "$warn_only" -eq 1 ] && exit 0
[ "$errors" -eq 0 ]
