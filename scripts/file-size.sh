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
    function reset() {
      prod = 0; test = 0; st = 0; depth = 0
      attr = 0; pdepth = 0; bdepth = 0
      head_seen = 0; item_kw = 0; semi_only = 0; body_opened = 0
      maxtest = 0; cur = 0
    }
    function clean(s) {
      sub(/\r$/, "", s)
      gsub(/\\./, "", s); gsub(/\047.\047/, "", s); gsub(/"[^"]*"/, "", s)
      sub(/\/\/.*/, "", s)
      return s
    }
    function strip_attrs(s,   i, n, ch) {
      if (attr > 0) {
        n = length(s)
        for (i = 1; i <= n; i++) {
          ch = substr(s, i, 1)
          if (ch == "[") attr++
          else if (ch == "]") { attr--; if (attr == 0) break }
        }
        if (attr > 0) return ""
        s = substr(s, i + 1)
      }
      while (s ~ /^[ \t]*#\[/) {
        sub(/^[ \t]*#\[/, "", s)
        attr = 1; n = length(s)
        for (i = 1; i <= n; i++) {
          ch = substr(s, i, 1)
          if (ch == "[") attr++
          else if (ch == "]") { attr--; if (attr == 0) break }
        }
        if (attr > 0) return ""
        s = substr(s, i + 1)
      }
      sub(/^[ \t]+/, "", s); sub(/[ \t]+$/, "", s)
      return s
    }
    function begin_test() {
      st = 1; cur = 0; depth = 0
      attr = 0; pdepth = 0; bdepth = 0
      head_seen = 0; item_kw = 0; semi_only = 0; body_opened = 0
    }
    function end_test() {
      st = 0
      if (cur > maxtest) maxtest = cur
      cur = 0; depth = 0; attr = 0; pdepth = 0; bdepth = 0
      head_seen = 0; item_kw = 0; semi_only = 0; body_opened = 0
    }
    function scan_test(s,   h, i, n, ch) {
      if (!head_seen) {
        s = strip_attrs(s)
        if (s == "") return "continue"
        head_seen = 1
        h = s
        sub(/^pub([ \t]*\([^)]*\))?[ \t]+/, "", h)
        while (h ~ /^(default|unsafe|async|extern)[ \t]+/ || h ~ /^const[ \t]+(fn|unsafe|extern)([ \t]|$)/) {
          sub(/^(default|unsafe|async|const|extern)[ \t]+/, "", h)
        }
        if (h ~ /^(static|type|use|let)([ \t(<{]|$)/ || (h ~ /^const([ \t]|$)/ && !(h ~ /^const[ \t]*\{/))) {
          item_kw = 1; semi_only = 1
        } else if (h ~ /^(fn|struct|enum|union|trait|impl|mod|macro_rules!|if|match|for|while|loop)([ \t(<{]|$)/) {
          item_kw = 1
        }
      } else {
        sub(/^[ \t]+/, "", s); sub(/[ \t]+$/, "", s)
      }
      n = length(s)
      for (i = 1; i <= n; i++) {
        ch = substr(s, i, 1)
        if (ch == "{") {
          if (!semi_only && depth == 0 && pdepth == 0 && bdepth == 0) body_opened = 1
          depth++
        } else if (ch == "}") {
          depth--
          if (depth < 0) return "prod"
        } else if (depth == 0) {
          if (ch == "(") pdepth++
          else if (ch == ")") {
            pdepth--
            if (pdepth < 0) return "prod"
          } else if (ch == "[") bdepth++
          else if (ch == "]") {
            bdepth--
            if (bdepth < 0) return "prod"
          }
        }
      }
      if (depth == 0 && pdepth == 0 && bdepth == 0) {
        if (body_opened) return "done"
        if (s ~ /;$/) return "done"
        if (!item_kw && !semi_only && s ~ /,$/) return "done"
      }
      return "continue"
    }
    function flush() {
      if (name != "") {
        if (cur > maxtest) maxtest = cur
        printf "%s %d %d %d\n", name, prod, test, maxtest
      }
    }
    FNR == 1 { flush(); reset(); name = FILENAME
      testfile = (FILENAME ~ /(^|\/)tests?\.rs$/ || FILENAME ~ /_tests\.rs$/ || FILENAME ~ /(^|\/)tests\//) }
    {
      if (testfile) { test++; cur++; next }
      if (st == 0) {
        if ($0 ~ /^[ \t]*#\[cfg\(test\)\]/) {
          begin_test()
          res = scan_test(clean($0))
          if (res == "prod") { end_test(); prod++; next }
          test++; cur++
          if (res == "done") end_test()
          next
        }
        prod++; next
      }
      res = scan_test(clean($0))
      if (res == "prod") { end_test(); prod++; next }
      test++; cur++
      if (res == "done") end_test()
    }
    END { flush() }'
}

rows=$(measure)
ceil_of() { [ -f "$EXC" ] && awk -v p="$1" '$1 == p { print $2; exit }' "$EXC" || true; }

errors=0 warns=0 oversoft=0 overhard=0
out=$(mktemp); trap 'rm -f "$out"' EXIT
ann() { [ "${GITHUB_ACTIONS:-}" = true ] && echo "::$1 file=$2::$3" || true; }

while read -r p prod test maxtest; do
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
    while read -r p prod _ _; do
      [ "$prod" -gt "$HARD" ] || continue
      old=$(ceil_of "$p")
      if [ -z "$old" ]; then
        if [ "$raise" -eq 1 ]; then echo "$p $prod"; else echo "not listing new oversized file $p ($prod); use --allow-raise" >&2; fi
      elif [ "$prod" -gt "$old" ] && [ "$raise" -eq 0 ]; then
        echo "$p $old"
      else
        echo "$p $prod"
      fi
    done <<< "$rows" | sort
  } > "$tmp"
  mv "$tmp" "$EXC"
  echo "wrote $EXC ($(grep -vc '^#' "$EXC") entries)"
  exit 0
fi

[ "$warn_only" -eq 1 ] && exit 0
[ "$errors" -eq 0 ]
