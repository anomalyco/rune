#!/usr/bin/env bash
# Stage, package, verify, and (optionally) publish Rune's 30-crate development build
# (`rune-ui`, eighteen `rune-ui-*` internal crates, five `rune-ui-*` vendored forks, and six
# public `rune-ui-*` companion crates) to crates.io without modifying any committed manifest in the repository.
#
# Usage:
#   scripts/publish-crates.sh --version 0.0.0-dev.1 [--rev <git-ref>] [--stage-dir <dir>]
#                             [--target-dir <dir>] [--skip-verify] [--publish] [--wait]
#
# Dry run by default: never uploads unless --publish is explicitly passed.
set -euo pipefail

REPO_ROOT="$(git rev-parse --show-toplevel)"
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"

usage() {
  cat <<'EOF'
Usage: scripts/publish-crates.sh --version <semver> [options]

Stages a clean git archive of <rev> outside the repository, rewrites only the
staged manifests for the 30-crate publish closure (rune-ui, eighteen rune-ui-*
internal crates, five rune-ui-* vendored forks, and six public rune-ui-*
companion crates), scans for public-repo hygiene and secrets, packages all 30
.crate archives in dependency order, verifies an isolated unpacked consumer
build, and publishes only when --publish is explicitly passed.

Options:
  --version <semver>   Required. SemVer 2.0.0 version (e.g. 0.0.0-dev.1).
                       Pre-release counters must be dot-separated (0.0.0-dev.N).
  --rev <git-ref>      Git revision to export via git archive (default: HEAD).
  --stage-dir <path>   Staging directory outside the repo (default: temp dir).
  --target-dir <path>  Optional CARGO_TARGET_DIR for packaging and verification.
  --skip-verify        Package and inspect .crate archives without compiling the
                       isolated consumer smoke test.
  --publish            Upload packaged crates to crates.io in dependency order.
                       Requires CARGO_REGISTRY_TOKEN in the environment.
  --wait               Wait out crates.io HTTP 429 rate limits during --publish
                       (5-crate initial burst, then 1 new crate per 10 minutes).
  -h, --help           Show this help message and exit.
EOF
}

VERSION=""
REV="HEAD"
STAGE_DIR=""
TARGET_DIR=""
DO_PUBLISH=0
DO_WAIT=0
SKIP_VERIFY=0
AUTO_STAGE_DIR=0

while [ "$#" -gt 0 ]; do
  case "$1" in
    --version)
      [ "$#" -ge 2 ] || { echo "error: --version requires a value" >&2; exit 2; }
      VERSION="$2"
      shift 2
      ;;
    --rev)
      [ "$#" -ge 2 ] || { echo "error: --rev requires a value" >&2; exit 2; }
      REV="$2"
      shift 2
      ;;
    --stage-dir)
      [ "$#" -ge 2 ] || { echo "error: --stage-dir requires a value" >&2; exit 2; }
      STAGE_DIR="$2"
      shift 2
      ;;
    --target-dir)
      [ "$#" -ge 2 ] || { echo "error: --target-dir requires a value" >&2; exit 2; }
      TARGET_DIR="$2"
      shift 2
      ;;
    --skip-verify)
      SKIP_VERIFY=1
      shift
      ;;
    --publish)
      DO_PUBLISH=1
      shift
      ;;
    --wait)
      DO_WAIT=1
      shift
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      printf 'error: unknown option: %s\n\n' "$1" >&2
      usage >&2
      exit 2
      ;;
  esac
done

if [ -z "$VERSION" ]; then
  echo "error: --version is required (for example: --version 0.0.0-dev.1)" >&2
  exit 2
fi

# Validate SemVer 2.0.0, requiring dot-separated numeric pre-release counters when using -dev.
if ! printf '%s\n' "$VERSION" | grep -Eq '^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z-]+(\.[0-9A-Za-z-]+)*)?$'; then
  printf 'error: invalid SemVer 2.0.0 version: %s\n' "$VERSION" >&2
  exit 2
fi
if printf '%s\n' "$VERSION" | grep -Eq '^[0-9]+\.[0-9]+\.[0-9]+-dev[0-9]+$'; then
  printf 'error: pre-release counter must be dot-separated (use %s-dev.N, not %s)\n' "${VERSION%%-*}" "$VERSION" >&2
  exit 2
fi

FULL_SHA="$(git -C "$REPO_ROOT" rev-parse --verify "${REV}^{commit}")"
SHORT_SHA="${FULL_SHA:0:12}"

to_host_path() {
  if command -v cygpath >/dev/null 2>&1; then
    cygpath -m "$1"
  else
    printf '%s\n' "$1"
  fi
}

to_unix_path() {
  if command -v cygpath >/dev/null 2>&1; then
    cygpath -u "$1"
  else
    printf '%s\n' "$1"
  fi
}

if [ -z "$STAGE_DIR" ]; then
  STAGE_DIR="$(mktemp -d -t rune-publish-XXXXXX)"
  AUTO_STAGE_DIR=1
else
  STAGE_DIR="$(to_unix_path "$STAGE_DIR")"
  mkdir -p "$STAGE_DIR"
fi
STAGE_DIR="$(cd "$STAGE_DIR" && pwd)"

REPO_CANON="$(cd "$REPO_ROOT" && pwd)"
case "$STAGE_DIR" in
  "$REPO_CANON"|"$REPO_CANON"/*)
    printf 'error: --stage-dir (%s) must be outside the repository (%s)\n' "$STAGE_DIR" "$REPO_CANON" >&2
    exit 2
    ;;
esac

if [ -n "$TARGET_DIR" ]; then
  TARGET_DIR="$(to_unix_path "$TARGET_DIR")"
  mkdir -p "$TARGET_DIR"
  TARGET_DIR="$(cd "$TARGET_DIR" && pwd)"
else
  TARGET_DIR="$STAGE_DIR/target"
  mkdir -p "$TARGET_DIR"
fi

CARGO_TARGET_HOST="$(to_host_path "$TARGET_DIR")"
export CARGO_TARGET_DIR="$CARGO_TARGET_HOST"

# 30-crate publish closure (core + public companion crates) in topological publish order:
#   folder|repo_package|published_name|lib_name|license
CRATES=(
  "crates/rune-motion|rune-motion|rune-ui-motion|rune_ui_motion|MIT"
  "crates/rune-justify|rune-justify|rune-ui-justify|rune_ui_justify|MIT"
  "crates/rune-staging|rune-staging|rune-ui-staging|rune_ui_staging|MIT"
  "crates/procwatch|procwatch|rune-ui-procwatch|rune_ui_procwatch|MIT"
  "crates/rune-taffy|rune-taffy|rune-ui-taffy|rune_ui_taffy|MIT"
  "vendor/tiny-skia-path|rune-tiny-skia-path|rune-ui-tiny-skia-path|rune_ui_tiny_skia_path|BSD-3-Clause"
  "vendor/accesskit_atspi_common|rune-accesskit-atspi-common|rune-ui-accesskit-atspi-common|accesskit_atspi_common|MIT OR Apache-2.0"
  "vendor/accesskit_macos|rune-accesskit-macos|rune-ui-accesskit-macos|accesskit_macos|MIT OR Apache-2.0"
  "vendor/accesskit_windows|rune-accesskit-windows|rune-ui-accesskit-windows|accesskit_windows|MIT OR Apache-2.0"
  "vendor/accesskit_unix|rune-accesskit-unix|rune-ui-accesskit-unix|accesskit_unix|MIT OR Apache-2.0"
  "crates/rune-core|rune-core|rune-ui-core|rune_ui_core|MIT"
  "crates/rune-paint|rune-paint|rune-ui-paint|rune_ui_paint|MIT"
  "crates/rune-present|rune-present|rune-ui-present|rune_ui_present|MIT"
  "crates/rune-gpu|rune-gpu|rune-ui-gpu|rune_ui_gpu|MIT"
  "crates/rune-image|rune-image|rune-ui-image|rune_ui_image|MIT"
  "crates/rune-spell|rune-spell|rune-ui-spell|rune_ui_spell|MIT"
  "crates/rune-speech|rune-speech|rune-ui-speech|rune_ui_speech|MIT"
  "crates/rune-text|rune-text|rune-ui-text|rune_ui_text|MIT AND OFL-1.1"
  "crates/rune-edit|rune-edit|rune-ui-edit|rune_ui_edit|MIT"
  "crates/rune-transfer|rune-transfer|rune-ui-transfer|rune_ui_transfer|MIT"
  "crates/rune-media|rune-media|rune-ui-media|rune_ui_media|MIT"
  "crates/rune-render|rune-render|rune-ui-render|rune_ui_render|MIT"
  "crates/rune-preview|rune-preview|rune-ui-preview|rune_ui_preview|MIT"
  "crates/rune|rune|rune-ui|rune|MIT"
  "crates/rune-register|rune-register|rune-ui-register|rune_register|MIT"
  "crates/rune-highlights|rune-highlights|rune-ui-highlights|rune_highlights|MIT AND Apache-2.0"
  "crates/rune-headless|rune-headless|rune-ui-headless|rune_headless|MIT"
  "crates/rune-mermaid|rune-mermaid|rune-ui-mermaid|rune_mermaid|MIT"
  "crates/rune-kit-core|rune-kit-core|rune-ui-kit-core|rune_kit_core|MIT AND OFL-1.1 AND (MIT OR Apache-2.0) AND Unicode-3.0"
  "crates/rune-kit|rune-kit|rune-ui-kit|rune_kit|MIT"
)
CRATE_COUNT="${#CRATES[@]}"

PATCHED_VENDOR_CRATES=(
  "wgpu-hal"
  "naga"
  "winit"
  "sctk-adwaita"
  "parley_engine"
)

SRC="$STAGE_DIR/src"
CRATES_OUT="$STAGE_DIR/crates"
VERIFY_DIR="$STAGE_DIR/verify"
UNPACKED_DIR="$VERIFY_DIR/unpacked"
CONSUMER_DIR="$VERIFY_DIR/consumer"

printf '==> Staging Rune %s from %s (%s)\n' "$VERSION" "$REV" "$SHORT_SHA"
printf '    stage-dir:  %s\n' "$STAGE_DIR"
printf '    target-dir: %s\n' "$TARGET_DIR"
if [ "$DO_PUBLISH" -eq 1 ]; then
  echo "    mode:       PUBLISH (--publish)"
else
  echo "    mode:       DRY RUN (pass --publish to upload)"
fi

# 1. Clean export of <rev> via git archive so uncommitted files never enter .crate archives.
rm -rf "$SRC" "$CRATES_OUT" "$VERIFY_DIR"
mkdir -p "$SRC" "$CRATES_OUT" "$UNPACKED_DIR" "$CONSUMER_DIR/src"
git -C "$REPO_ROOT" archive --format=tar "$FULL_SHA" | tar -xf - -C "$SRC"
rm -f "$SRC/Cargo.lock"

# The crates.io forks Rune still patches at [patch.crates-io]. They stay patches, not path
# dependencies, because an app that builds Rune must patch them at the same rev too (Cargo does not
# inherit patches from a dependency). Read from the staged root manifest, so this list can never
# drift from it again: each entry is "crate|vendor path".
PATCHED_VENDOR_CRATES=()
while IFS='|' read -r patch_crate patch_path; do
  [ -n "$patch_crate" ] || continue
  PATCHED_VENDOR_CRATES+=("$patch_crate|$patch_path")
done <<< "$(awk '
  { sub(/\r$/, "") }
  /^\[patch\.crates-io\][ \t]*$/ { in_patch = 1; next }
  /^\[/ { in_patch = 0 }
  in_patch && /^[ \t]*(#|$)/ { next }
  in_patch {
    seen++
    if ($0 ~ /^[A-Za-z0-9_-]+[ \t]*=[ \t]*\{.*path[ \t]*=[ \t]*"[^"]+"/) {
      crate = $0
      sub(/[ \t]*=.*/, "", crate)
      path = $0
      sub(/.*path[ \t]*=[ \t]*"/, "", path)
      sub(/".*/, "", path)
      print crate "|" path
      parsed++
    } else {
      printf("error: unparsed [patch.crates-io] entry: %s\n", $0) > "/dev/stderr"
      bad = 1
    }
  }
  END {
    if (bad || seen == 0 || seen != parsed) { exit 1 }
  }
' "$SRC/Cargo.toml")"
if [ "${#PATCHED_VENDOR_CRATES[@]}" -eq 0 ]; then
  echo "error: no [patch.crates-io] path entries found in $SRC/Cargo.toml" >&2
  exit 1
fi

# Locate the crates.io README template (prefer archived copy, fall back to script's sibling).
if [ -f "$SRC/scripts/publish-crates-readme.md" ]; then
  README_TEMPLATE="$SRC/scripts/publish-crates-readme.md"
elif [ -f "$SCRIPT_DIR/publish-crates-readme.md" ]; then
  README_TEMPLATE="$SCRIPT_DIR/publish-crates-readme.md"
else
  echo "error: missing scripts/publish-crates-readme.md template" >&2
  exit 1
fi

# 2. Verify crate-local default fonts and OFL licenses in crates/rune-text/assets/
#    exist and match crates/rune/assets/ byte-for-byte, and verify default_fonts.rs
#    uses crate-local paths.
echo "==> Verifying crate-local default fonts in staged rune-ui-text"
FONT_FILES=(
  "Inter-Regular.ttf"
  "Inter-Medium.ttf"
  "Inter-SemiBold.ttf"
  "IBMPlexMono-Regular.ttf"
  "Inter-LICENSE.txt"
  "IBMPlexMono-LICENSE.txt"
  "web/Inter-Regular.ttf"
  "web/Inter-Medium.ttf"
  "web/Inter-SemiBold.ttf"
  "web/first/Inter-Regular.ttf"
  "web/first/Inter-Medium.ttf"
  "web/first/Inter-SemiBold.ttf"
)
for rel in "${FONT_FILES[@]}"; do
  src_f="$SRC/crates/rune/assets/$rel"
  dst_f="$SRC/crates/rune-text/assets/$rel"
  [ -f "$src_f" ] || { printf 'error: expected font asset missing at %s: %s\n' "$SHORT_SHA" "$rel" >&2; exit 1; }
  [ -f "$dst_f" ] || { printf 'error: expected crate-local rune-text font asset missing at %s: %s\n' "$SHORT_SHA" "$rel" >&2; exit 1; }
  if ! cmp -s "$src_f" "$dst_f"; then
    printf 'error: crates/rune-text/assets/%s differs from crates/rune/assets/%s at %s\n' "$rel" "$rel" "$SHORT_SHA" >&2
    exit 1
  fi
done

DEFAULT_FONTS_RS="$SRC/crates/rune-text/src/fonts/default_fonts.rs"
[ -f "$DEFAULT_FONTS_RS" ] || { echo "error: missing crates/rune-text/src/fonts/default_fonts.rs" >&2; exit 1; }
if grep -q '../../../rune/assets/' "$DEFAULT_FONTS_RS"; then
  echo "error: leftover ../../../rune/assets/ path in staged default_fonts.rs" >&2
  exit 1
fi
local_font_count="$(grep -c 'include_bytes!("../../assets/' "$DEFAULT_FONTS_RS" || true)"
if [ "$local_font_count" -lt 7 ]; then
  printf 'error: expected at least 7 crate-local font include_bytes! paths, found %s\n' "$local_font_count" >&2
  exit 1
fi

# Verify crate-local WGSL shader copies in crates/rune-paint/shaders/ exist and match the
# canonical shaders in crates/rune-render/src/shaders/ (byte-exact after CRLF -> LF).
echo "==> Verifying crate-local WGSL shader sources in staged rune-ui-paint"
PAINT_SHADER_FILES=(
  "clip.wgsl"
  "shader.wgsl"
  "outline.wgsl"
  "layer_blur.wgsl"
  "backdrop_blur.wgsl"
  "backdrop_composite.wgsl"
)
if python3 -c 'import sys' >/dev/null 2>&1; then
  shader_cmp_mode="python3"
elif command -v perl >/dev/null 2>&1; then
  shader_cmp_mode="perl"
else
  echo "error: python3 or perl is required to verify CRLF-normalized shader parity" >&2
  exit 1
fi
shaders_equal_lf() {
  case "$shader_cmp_mode" in
    python3)
      python3 -c 'import pathlib, sys; a, b = (pathlib.Path(p).read_bytes().replace(b"\r\n", b"\n") for p in sys.argv[1:3]); sys.exit(0 if a == b else 1)' "$1" "$2"
      ;;
    perl)
      perl -0777 -e '
        sub rd { open my $fh, "<:raw", $_[0] or exit 2; local $/; my $s = <$fh>; $s =~ s/\r\n/\n/g; $s }
        exit(rd($ARGV[0]) eq rd($ARGV[1]) ? 0 : 1);
      ' "$1" "$2"
      ;;
  esac
}
for rel in "${PAINT_SHADER_FILES[@]}"; do
  src_f="$SRC/crates/rune-render/src/shaders/$rel"
  dst_f="$SRC/crates/rune-paint/shaders/$rel"
  [ -f "$src_f" ] || { printf 'error: expected shader source missing at %s: %s\n' "$SHORT_SHA" "$rel" >&2; exit 1; }
  [ -f "$dst_f" ] || { printf 'error: expected crate-local rune-paint shader missing at %s: %s\n' "$SHORT_SHA" "$rel" >&2; exit 1; }
  if ! shaders_equal_lf "$src_f" "$dst_f"; then
    printf 'error: crates/rune-paint/shaders/%s differs from crates/rune-render/src/shaders/%s at %s\n' "$rel" "$rel" "$SHORT_SHA" >&2
    exit 1
  fi
done

# Copy MIT LICENSE into each MIT crate folder so every .crate tarball includes its license text.
[ -f "$SRC/LICENSE" ] || { echo "error: missing root LICENSE file" >&2; exit 1; }
for entry in "${CRATES[@]}"; do
  IFS='|' read -r dir _repo_pkg _pub_name _lib_name _lic <<< "$entry"
  case "$dir" in
    vendor/*) continue ;;
  esac
  if [ ! -f "$SRC/$dir/LICENSE" ]; then
    cp "$SRC/LICENSE" "$SRC/$dir/LICENSE"
  fi
done

# Render crates.io README for rune-ui.
awk -v ver="$VERSION" -v rev="$FULL_SHA" '
  {
    sub(/\r$/, "")
    gsub(/[{][{]VERSION[}][}]/, ver)
    gsub(/[{][{]REV[}][}]/, rev)
    print
  }
' "$README_TEMPLATE" > "$SRC/crates/rune/README.crates-io.md"

# 3. Rewrite staged root Cargo.toml to include only the staged CRATES members and map
#    internal [workspace.dependencies] entries to their published rune-ui* names with exact =<ver>,
#    deriving both the member list and the registry map from the single CRATES inventory above.
echo "==> Rewriting staged manifests"
CRATES_SPEC="$(printf '%s\n' "${CRATES[@]}")"
CRATES_SPEC="$CRATES_SPEC" awk -v ver="$VERSION" '
  BEGIN {
    in_members = 0
    in_default_members = 0
    in_ws_deps = 0
    member_count = 0
    n = split(ENVIRON["CRATES_SPEC"], rows, "\n")
    for (i = 1; i <= n; i++) {
      if (rows[i] == "") continue
      split(rows[i], f, "|")
      member_dirs[++member_count] = f[1]
      map[f[2]] = f[3]
      if (f[1] ~ /^crates\//) {
        expected_ws[f[2]] = 1
      }
    }
  }
  function print_members(key,   i) {
    print key " = ["
    for (i = 1; i <= member_count; i++) {
      print "    \"" member_dirs[i] "\","
    }
    print "]"
  }
  {
    sub(/\r$/, "")
    if (in_members) {
      if ($0 ~ /^\]/) { in_members = 0 }
      next
    }
    if (in_default_members) {
      if ($0 ~ /^\]/) { in_default_members = 0 }
      next
    }
    if ($0 ~ /^\[/) {
      in_ws_deps = ($0 ~ /^\[workspace\.dependencies\][ \t]*$/)
    }
    if ($0 ~ /^members[ \t]*=[ \t]*\[/) {
      print_members("members")
      if ($0 !~ /\][ \t]*$/) { in_members = 1 }
      next
    }
    if ($0 ~ /^default-members[ \t]*=[ \t]*\[/) {
      print_members("default-members")
      if ($0 !~ /\][ \t]*$/) { in_default_members = 1 }
      next
    }
    if ($0 ~ /^exclude[ \t]*=[ \t]*\[/) {
      # Remove only the five path-dep vendor forks that become staged workspace members;
      # the [patch.crates-io] vendor forks stay excluded.
      gsub(/"vendor\/(tiny-skia-path|accesskit_(atspi_common|macos|windows|unix))",[ \t]*/, "")
      gsub(/,[ \t]*"vendor\/(tiny-skia-path|accesskit_(atspi_common|macos|windows|unix))"/, "")
      print
      next
    }
    if (in_ws_deps) {
      for (k in map) {
        pat = "^" k "[ \t]*=[ \t]*[{]"
        if ($0 ~ pat) {
          sub(/[{][ \t]*/, "{ package = \"" map[k] "\", version = \"=" ver "\", ")
          rewritten_ws[k] = 1
          break
        }
      }
    }
    print
  }
  END {
    missing = 0
    for (k in expected_ws) {
      if (!(k in rewritten_ws)) {
        printf "error: staged [workspace.dependencies] missing entry for %s\n", k > "/dev/stderr"
        missing = 1
      }
    }
    if (missing) exit 1
  }
' "$SRC/Cargo.toml" > "$SRC/Cargo.toml.tmp"
mv "$SRC/Cargo.toml.tmp" "$SRC/Cargo.toml"

# Rewrite vendor/tiny-skia-path manifest and strip upstream crates.io packaging artifacts.
rm -f "$SRC/vendor/tiny-skia-path/.cargo_vcs_info.json" "$SRC/vendor/tiny-skia-path/Cargo.toml.orig"
awk -v ver="$VERSION" '
  BEGIN { section = ""; added_homepage = 0 }
  function finish_pkg() {
    if (!added_homepage) {
      print "homepage = \"https://anoma.ly/team/rune\""
      added_homepage = 1
    }
  }
  {
    sub(/\r$/, "")
    if ($0 ~ /^\[/) {
      if (section == "[package]") { finish_pkg() }
      section = $0
      print
      next
    }
    if (section == "[package]") {
      if ($0 ~ /^name[ \t]*=/) { print "name = \"rune-ui-tiny-skia-path\""; next }
      if ($0 ~ /^version[ \t]*=/) { print "version = \"" ver "\""; next }
      if ($0 ~ /^description[ \t]*=/) { print "description = \"Internal crate of rune-ui: tiny-skia-path fork with Skia conic splitting and stroker patches.\""; next }
      if ($0 ~ /^documentation[ \t]*=/) { next }
      if ($0 ~ /^readme[ \t]*=/) { print "readme = false"; next }
      if ($0 ~ /^license[ \t]*=/) { print "license = \"BSD-3-Clause\""; next }
      if ($0 ~ /^repository[ \t]*=/) { print "repository = \"https://github.com/anomalyco/rune\""; next }
      if ($0 ~ /^homepage[ \t]*=/) { print "homepage = \"https://anoma.ly/team/rune\""; added_homepage = 1; next }
    }
    if (section == "[lib]" && $0 ~ /^name[ \t]*=/) {
      print "name = \"rune_ui_tiny_skia_path\""
      next
    }
    print
  }
  END {
    if (section == "[package]") { finish_pkg() }
  }
' "$SRC/vendor/tiny-skia-path/Cargo.toml" > "$SRC/vendor/tiny-skia-path/Cargo.toml.tmp"
mv "$SRC/vendor/tiny-skia-path/Cargo.toml.tmp" "$SRC/vendor/tiny-skia-path/Cargo.toml"

# Stage the four AccessKit forks as crates.io's `rune-ui-accesskit-*`: their `[lib] name` stays
# `accesskit_*` (Rune imports them by those names), their manifests lose the crates.io packaging
# artifacts and point at Rune, and `vendor/accesskit_unix`'s sibling dependency names the staged
# `rune-ui-accesskit-atspi-common` at this version.
stage_vendor_accesskit_manifest() {
  local name="$1"
  local pub_name="$2"
  local lic="$3"
  local dir="$SRC/vendor/$name"
  rm -f "$dir/.cargo_vcs_info.json" "$dir/Cargo.toml.orig"
  awk -v pub_name="$pub_name" -v ver="$VERSION" -v lic="$lic" '
    BEGIN { section = ""; added_homepage = 0 }
    function finish_pkg() {
      if (!added_homepage) {
        print "homepage = \"https://anoma.ly/team/rune\""
        added_homepage = 1
      }
    }
    {
      sub(/\r$/, "")
      if ($0 ~ /^\[/) {
        if (section == "[package]") { finish_pkg() }
        section = $0
        print
        next
      }
      if (section == "[package]") {
        if ($0 ~ /^name[ \t]*=/) { print "name = \"" pub_name "\""; next }
        if ($0 ~ /^version[ \t]*=/) { print "version = \"" ver "\""; next }
        if ($0 ~ /^description[ \t]*=/) {
          desc = $0
          sub(/^description[ \t]*=[ \t]*"/, "", desc)
          sub(/"[ \t]*$/, "", desc)
          if (desc !~ /^Internal crate of rune-ui:/) { desc = "Internal crate of rune-ui: " desc }
          print "description = \"" desc "\""
          next
        }
        if ($0 ~ /^documentation[ \t]*=/) { next }
        if ($0 ~ /^readme[ \t]*=/) { print "readme = false"; next }
        if ($0 ~ /^license[ \t]*=/) { print "license = \"" lic "\""; next }
        if ($0 ~ /^repository[ \t]*=/) { print "repository = \"https://github.com/anomalyco/rune\""; next }
        if ($0 ~ /^homepage[ \t]*=/) { print "homepage = \"https://anoma.ly/team/rune\""; added_homepage = 1; next }
      }
      if (section == "[dependencies.accesskit_atspi_common]") {
        if ($0 ~ /^package[ \t]*=/) { print "package = \"rune-ui-accesskit-atspi-common\""; next }
        if ($0 ~ /^version[ \t]*=/) { print "version = \"=" ver "\""; next }
      }
      print
    }
    END { if (section == "[package]") { finish_pkg() } }
  ' "$dir/Cargo.toml" > "$dir/Cargo.toml.tmp"
  mv "$dir/Cargo.toml.tmp" "$dir/Cargo.toml"
}

for entry in "${CRATES[@]}"; do
  IFS='|' read -r dir _repo_pkg pub_name _lib_name lic <<< "$entry"
  case "$dir" in
    vendor/accesskit_*) stage_vendor_accesskit_manifest "${dir#vendor/}" "$pub_name" "$lic" ;;
  esac
done

# Rewrite each of the crates/* staged Cargo.toml manifests (the vendor forks are staged above).
rewrite_crate_manifest() {
  local dir="$1"
  local pub_name="$2"
  local lib_name="$3"
  local lic="$4"
  local manifest="$SRC/$dir/Cargo.toml"

  awk -v pub_name="$pub_name" -v lib_name="$lib_name" -v ver="$VERSION" -v lic="$lic" '
    BEGIN {
      section = ""
      skip_section = 0
      pkg_flushed = 0
      default_lib = pub_name
      gsub(/-/, "_", default_lib)
      is_public_crate = (pub_name == "rune-ui" || \
        pub_name == "rune-ui-register" || \
        pub_name == "rune-ui-highlights" || \
        pub_name == "rune-ui-headless" || \
        pub_name == "rune-ui-mermaid" || \
        pub_name == "rune-ui-kit-core" || \
        pub_name == "rune-ui-kit")
    }
    function flush_pkg() {
      if (pkg_flushed) return
      pkg_flushed = 1
      print "repository = \"https://github.com/anomalyco/rune\""
      print "homepage = \"https://anoma.ly/team/rune\""
      print "autotests = false"
      print "autoexamples = false"
      print "autobenches = false"
      if (pub_name == "rune-ui") {
        print "documentation = \"https://anoma.ly/team/rune\""
        print "readme = \"README.crates-io.md\""
        print "keywords = [\"gui\", \"ui\", \"wgpu\", \"graphics\", \"framework\"]"
        print "categories = [\"gui\", \"graphics\"]"
        print "exclude = [\"assets/*\", \"tests/*\", \"examples/*\", \"benches/*\", \"README.md\"]"
        print ""
        print "[package.metadata.docs.rs]"
        print "targets = [\"x86_64-unknown-linux-gnu\"]"
      } else {
        print "readme = false"
        if (pub_name == "rune-ui-mermaid") {
          print "exclude = [\"tests/*\", \"examples/*\", \"benches/*\", \"fixtures/*\"]"
        } else {
          print "exclude = [\"tests/*\", \"examples/*\", \"benches/*\"]"
        }
      }
      if (lib_name != "" && lib_name != default_lib) {
        print ""
        print "[lib]"
        print "name = \"" lib_name "\""
      }
    }
    {
      sub(/\r$/, "")
      if ($0 ~ /^\[/) {
        if (section == "[package]") {
          flush_pkg()
          print ""
        }
        section = $0
        if ($0 ~ /^\[\[(test|example|bench)\]\][ \t]*$/) {
          skip_section = 1
          next
        }
        skip_section = 0
        print
        next
      }
      if (skip_section) { next }
      if (section == "[package]") {
        if ($0 ~ /^name[ \t]*=/) { print "name = \"" pub_name "\""; next }
        if ($0 ~ /^version[ \t]*=/) { print "version = \"" ver "\""; next }
        if ($0 ~ /^publish[ \t]*=/) { next }
        if ($0 ~ /^(autotests|autoexamples|autobenches)[ \t]*=/) { next }
        if ($0 ~ /^repository[ \t]*=|^homepage[ \t]*=|^documentation[ \t]*=|^readme[ \t]*=|^exclude[ \t]*=/) { next }
        if ($0 ~ /^license(\.workspace)?[ \t]*=/) {
          print "license = \"" lic "\""
          next
        }
        if (!is_public_crate && $0 ~ /^description[ \t]*=[ \t]*"/) {
          desc = $0
          sub(/^description[ \t]*=[ \t]*"/, "", desc)
          sub(/"[ \t]*$/, "", desc)
          if (desc !~ /^Internal crate of rune-ui:/) {
            desc = "Internal crate of rune-ui: " desc
          }
          print "description = \"" desc "\""
          next
        }
      }
      if (pub_name == "rune-ui-text" && $0 ~ /^tiny-skia-path[ \t]*=/) {
        print "tiny-skia-path = { package = \"rune-ui-tiny-skia-path\", version = \"=" ver "\", path = \"../../vendor/tiny-skia-path\" }"
        next
      }
      # The AccessKit adapters are path dependencies of crates/rune in the repo; publish them as the
      # staged rune-ui-accesskit-* crates (their forks, as rune-ui-tiny-skia-path is).
      if (pub_name == "rune-ui" && $0 ~ /^accesskit_(macos|windows|unix)[ \t]*=/) {
        line = $0
        gsub(/package = "rune-accesskit-/, "package = \"rune-ui-accesskit-", line)
        sub(/path = "/, "version = \"=" ver "\", path = \"", line)
        print line
        next
      }
      # Upstream crates.io parley_engine 0.12.0 does not define the patch-only
      # `line-dictionaries` feature; Cargo rejects publishing a crate that requests an
      # unknown feature from crates.io. Dropping it in the staged manifest lets
      # rune-ui-text publish cleanly while vendor/parley_engine still uses Windows icu.dll
      # for word and SA line boundaries (and `segmenter-dictionaries` still opts into ICU4X).
      if (pub_name == "rune-ui-text" && $0 ~ /^parley_engine[ \t]*=.*line-dictionaries/) {
        print "parley_engine = { workspace = true }"
        next
      }
      print
    }
    END {
      if (section == "[package]") { flush_pkg() }
    }
  ' "$manifest" > "$manifest.tmp"
  mv "$manifest.tmp" "$manifest"
}

for entry in "${CRATES[@]}"; do
  IFS='|' read -r dir _repo_pkg pub_name lib_name lic <<< "$entry"
  case "$dir" in
    vendor/*) ;;
    *) rewrite_crate_manifest "$dir" "$pub_name" "$lib_name" "$lic" ;;
  esac
done

# Verify every non-dev internal path dependency of every staged crate is rewritten with an
# exact version and ordered strictly earlier in CRATES (topological publish closure).
STAGED_MANIFESTS=()
for entry in "${CRATES[@]}"; do
  IFS='|' read -r dir _ <<< "$entry"
  STAGED_MANIFESTS+=("$SRC/$dir/Cargo.toml")
done
CRATES_SPEC="$CRATES_SPEC" awk -v ver="$VERSION" -v src_root="$SRC" '
  BEGIN {
    n = split(ENVIRON["CRATES_SPEC"], rows, "\n")
    idx = 0
    for (i = 1; i <= n; i++) {
      if (rows[i] == "") continue
      split(rows[i], f, "|")
      idx++
      dir_order[src_root "/" f[1] "/Cargo.toml"] = idx
      dir_name[idx] = f[1]
      pkg_order[f[2]] = idx
      pub_order[f[3]] = idx
    }
    errors = 0
    in_ws_deps = 0
    in_dep_sec = 0
  }
  function extract_quoted(line, key,   s) {
    if (!match(line, key "[ \t]*=[ \t]*\"[^\"]+\"")) return ""
    s = substr(line, RSTART, RLENGTH)
    sub("^" key "[ \t]*=[ \t]*\"", "", s)
    sub("\"$", "", s)
    return s
  }
  FNR == 1 {
    is_root = (FILENAME == src_root "/Cargo.toml")
    cur_idx = is_root ? 0 : dir_order[FILENAME]
    in_ws_deps = 0
    in_dep_sec = 0
  }
  {
    line = $0
    sub(/\r$/, "", line)
    sub(/#.*/, "", line)
    gsub(/^[ \t]+|[ \t]+$/, "", line)
    if (line == "") next
    if (line ~ /^\[/) {
      if (is_root) {
        in_ws_deps = (line ~ /^\[workspace\.dependencies\]$/)
      } else {
        in_dep_sec = (line ~ /^\[(target\..+\.)?(build-)?dependencies\]$/)
      }
      next
    }
    if (is_root && in_ws_deps) {
      if (match(line, /^[A-Za-z0-9_-]+[ \t]*=[ \t]*\{/)) {
        k = substr(line, RSTART, RLENGTH)
        sub(/[ \t]*=[ \t]*\{$/, "", k)
        if (line ~ /path[ \t]*=[ \t]*"/) {
          ws_path[k] = 1
          ws_ver[k] = extract_quoted(line, "version")
          ws_pkg[k] = extract_quoted(line, "package")
          if (ws_pkg[k] == "") ws_pkg[k] = k
        }
      }
      next
    }
    if (!is_root && in_dep_sec) {
      if (!match(line, /^[A-Za-z0-9_-]+[ \t]*=[ \t]*\{/)) next
      k = substr(line, RSTART, RLENGTH)
      sub(/[ \t]*=[ \t]*\{$/, "", k)
      dep_pkg = extract_quoted(line, "package")
      lookup = (dep_pkg != "") ? dep_pkg : k
      if (line ~ /workspace[ \t]*=[ \t]*true/ && (lookup in ws_path)) {
        if (ws_ver[lookup] != "=" ver) {
          printf "error: %s depends on unlisted workspace crate `%s` (add it to CRATES in scripts/publish-crates.sh)\n", dir_name[cur_idx], lookup > "/dev/stderr"
          errors = 1
        } else {
          dep_ord = (ws_pkg[lookup] in pub_order) ? pub_order[ws_pkg[lookup]] : pkg_order[lookup]
          if (dep_ord == "" || dep_ord >= cur_idx) {
            printf "error: %s depends on `%s`, which must appear earlier in CRATES\n", dir_name[cur_idx], lookup > "/dev/stderr"
            errors = 1
          }
        }
      } else if (line ~ /path[ \t]*=[ \t]*"/) {
        dv = extract_quoted(line, "version")
        if (dv != "=" ver) {
          printf "error: %s has unversioned path dependency `%s` (add it to CRATES and rewrite its version)\n", dir_name[cur_idx], lookup > "/dev/stderr"
          errors = 1
        } else {
          dep_ord = (lookup in pub_order) ? pub_order[lookup] : pkg_order[lookup]
          if (dep_ord == "" || dep_ord >= cur_idx) {
            printf "error: %s path-depends on `%s`, which must appear earlier in CRATES\n", dir_name[cur_idx], lookup > "/dev/stderr"
            errors = 1
          }
        }
      }
    }
  }
  END {
    if (errors) exit 1
  }
' "$SRC/Cargo.toml" "${STAGED_MANIFESTS[@]}"

# 4. Scan staged files (and later unpacked .crate files) for public-repo hygiene and secrets.
# Bracketed letters keep the patterns identical without matching this script itself.
HYGIENE_RE='[/]Users[/]|[/]private[/]var[/]|\.ts\.net|ses_[A-Za-z0-9]{20}'
SECRET_RE='(^|[^A-Za-z0-9_])([c]io[A-Za-z0-9]{30,}|[g]hp_[A-Za-z0-9]{20,}|[g]ithub_pat_[A-Za-z0-9_]{20,}|[A]KIA[0-9A-Z]{16}|-----BEGIN (RSA |EC |OPENSSH )?PRIVATE [K]EY-----)'

scan_tree() {
  local label="$1"
  shift
  local hit_tmp
  hit_tmp="$(mktemp)"
  {
    find "$@" -type f \
        ! -path '*/tests/*' \
        ! -path '*/examples/*' \
        ! -path '*/benches/*' \
        ! -name '*.ttf' \
        ! -name '*.png' \
        ! -name '*.dxbc' \
        ! -name '*.metallib' \
        ! -name '*.bin' \
        ! -name '*.crate' \
        -print0 \
      | xargs -0 grep -HnE -- "$HYGIENE_RE" 2>/dev/null \
      | grep -Fv 'host.example.ts.net' \
      | grep -Ev '(^|/)src/tray/file_drop_tests\.rs:[0-9]+:.*(/Users/alice/)' || true
    find "$@" -type f \
        ! -path '*/tests/*' \
        ! -path '*/examples/*' \
        ! -path '*/benches/*' \
        ! -name '*.ttf' \
        ! -name '*.png' \
        ! -name '*.dxbc' \
        ! -name '*.metallib' \
        ! -name '*.bin' \
        ! -name '*.crate' \
        -print0 \
      | xargs -0 grep -HnE -- "$SECRET_RE" 2>/dev/null || true
  } > "$hit_tmp"
  if [ -s "$hit_tmp" ]; then
    printf 'error: hygiene/secret scan failed (%s):\n' "$label" >&2
    cat "$hit_tmp" >&2
    rm -f "$hit_tmp"
    exit 1
  fi
  rm -f "$hit_tmp"
}

echo "==> Scanning staged crate trees for public-repo hygiene and secrets"
STAGED_SCAN_DIRS=()
for entry in "${CRATES[@]}"; do
  IFS='|' read -r dir _ <<< "$entry"
  STAGED_SCAN_DIRS+=("$SRC/$dir")
done
scan_tree "staged sources" "${STAGED_SCAN_DIRS[@]}"

# 5. Package all staged workspace crates with cargo package --workspace --no-verify --allow-dirty
#    (resolves sibling unpublished crates and validates all crates.io dependencies/features).
printf '==> Packaging %d crates (workspace topological order)\n' "$CRATE_COUNT"
STAGE_MANIFEST_HOST="$(to_host_path "$SRC/Cargo.toml")"
cargo package --manifest-path "$STAGE_MANIFEST_HOST" --workspace --no-verify --allow-dirty

MAX_CRATE_BYTES=$((10 * 1024 * 1024))
WARN_CRATE_BYTES=$((5 * 1024 * 1024))

MANIFEST_ROWS=()
idx=0
for entry in "${CRATES[@]}"; do
  idx=$((idx + 1))
  IFS='|' read -r _dir _repo_pkg pub_name _lib_name lic <<< "$entry"

  pkg_crate="$TARGET_DIR/package/${pub_name}-${VERSION}.crate"
  [ -f "$pkg_crate" ] || { printf 'error: expected packaged archive missing: %s\n' "$pkg_crate" >&2; exit 1; }
  cp "$pkg_crate" "$CRATES_OUT/${pub_name}-${VERSION}.crate"

  bytes="$(wc -c < "$pkg_crate" | tr -d ' ')"
  files="$(tar -tzf "$pkg_crate" | wc -l | tr -d ' ')"

  # Verify archive paths never escape the crate root.
  bad_paths="$(tar -tzf "$pkg_crate" | awk -v prefix="${pub_name}-${VERSION}/" '
    {
      if ($0 ~ /^\// || $0 ~ /(^|\/)\.\.(\/|$)/ || index($0, prefix) != 1) {
        print
      }
    }
  ')"
  if [ -n "$bad_paths" ]; then
    printf 'error: %s contains unsafe archive paths:\n%s\n' "$pub_name" "$bad_paths" >&2
    exit 1
  fi

  if [ "$bytes" -ge "$MAX_CRATE_BYTES" ]; then
    printf 'error: %s is %s bytes (exceeds crates.io 10 MiB limit)\n' "$pub_name" "$bytes" >&2
    exit 1
  elif [ "$bytes" -ge "$WARN_CRATE_BYTES" ]; then
    printf 'warning: %s is %s bytes (over 5 MiB)\n' "$pub_name" "$bytes" >&2
  fi

  mib="$(awk -v b="$bytes" 'BEGIN { printf "%.2f", b / 1048576 }')"
  MANIFEST_ROWS+=("$(printf '%2d  %-30s  %-14s  %5s  %10s  %6s MiB  %s' "$idx" "$pub_name" "$VERSION" "$files" "$bytes" "$mib" "$lic")")
done

printf '\n==> Packaged crates (%s @ %s)\n' "$VERSION" "$SHORT_SHA"
printf '%2s  %-30s  %-14s  %5s  %10s  %10s  %s\n' "#" "Package" "Version" "Files" "Size (B)" "Size" "License"
printf '%2s  %-30s  %-14s  %5s  %10s  %10s  %s\n' "--" "------------------------------" "--------------" "-----" "----------" "----------" "----------------"
for row in "${MANIFEST_ROWS[@]}"; do
  printf '%s\n' "$row"
done
printf '\nArchives written to: %s\n' "$CRATES_OUT"

# 6. Unpack all staged .crate archives, re-scan unpacked contents, and generate the isolated consumer crate.
echo "==> Unpacking .crate archives into isolated consumer workspace"
for entry in "${CRATES[@]}"; do
  IFS='|' read -r _dir _repo_pkg pub_name _lib_name _lic <<< "$entry"
  tar -xzf "$CRATES_OUT/${pub_name}-${VERSION}.crate" -C "$UNPACKED_DIR"
done
scan_tree "unpacked .crate archives" "$UNPACKED_DIR"

{
  cat <<EOF
[package]
name = "rune-ui-consumer-smoke"
version = "0.1.0"
edition = "2024"

[features]
default = ["rune-ui/default"]
webgl = ["rune-ui/webgl"]
embedded-fonts = ["rune-ui/embedded-fonts"]

[dependencies]
rune-ui = { version = "=$VERSION", default-features = false }
rune-ui-headless = "=$VERSION"
rune-ui-kit-core = { version = "=$VERSION", features = ["markdown", "mermaid", "math"] }
rune-ui-kit = "=$VERSION"
rune-ui-register = "=$VERSION"

[patch.crates-io]
EOF
  for entry in "${CRATES[@]}"; do
    IFS='|' read -r _dir _repo_pkg pub_name _lib_name _lic <<< "$entry"
    printf '%s = { path = "../unpacked/%s-%s" }\n' "$pub_name" "$pub_name" "$VERSION"
  done
  for v in "${PATCHED_VENDOR_CRATES[@]}"; do
    IFS='|' read -r patch_crate patch_path <<< "$v"
    printf '%s = { path = "../../src/%s" }\n' "$patch_crate" "$patch_path"
  done
} > "$CONSUMER_DIR/Cargo.toml"

cat > "$CONSUMER_DIR/src/main.rs" <<'EOF'
use std::any::TypeId;

use rune::render::cpu_boot::{CpuPainter, Scene, Target};
use rune::{AppSpec, Color, Cx, El, Env, Runtime, col, text};
use rune_headless::Placement;
use rune_kit::{Button, Kit};
use rune_register::{collect, register, slice};

slice!(SMOKE_ITEMS: &'static str);
register!(SMOKE_ITEMS: &'static str = ["smoke"]);

fn view(_: &(), _: &mut Cx<()>) -> El {
    let kit = Kit::neutral(true);
    let _placement = Placement::BottomStart;
    col()
        .w_full()
        .h_full()
        .center()
        .gap(8.0)
        .fill(Color { r: 0.1, g: 0.12, b: 0.16, a: 1.0 })
        .child(text("Hello, Rune").color(Color { r: 1.0, g: 1.0, b: 1.0, a: 1.0 }))
        .child(Button::new("Hello").build(&kit))
}

#[allow(dead_code)]
fn readme_example_compiles() {
    let _spec = AppSpec::new("Hello", (400.0, 240.0), || (), view);
}

fn verify_companions() {
    assert_eq!(
        TypeId::of::<rune_kit::Kit>(),
        TypeId::of::<rune_kit_core::Kit>(),
        "rune-ui-kit and rune-ui-kit-core must share one canonical Kit TypeId",
    );
    let _btn = Button::new("Hello").build(&Kit::neutral(true));
    let _placement = Placement::BottomStart;
    let items = collect(&SMOKE_ITEMS);
    #[cfg(not(target_family = "wasm"))]
    assert_eq!(items, ["smoke"]);
    #[cfg(target_family = "wasm")]
    assert!(items.is_empty());
}

fn render_offscreen() -> usize {
    let (w, h) = (160u32, 80u32);
    let env = Env { system_dark: true, scale: 1.0 };
    let mut rt = Runtime::new((), view, (w as f32, h as f32), env);
    rt.frame(0.0);
    assert!(!rt.instances.is_empty(), "expected draw instances from Runtime::frame");

    let mut painter = CpuPainter::new(1);
    let _ = painter.fill_masks(&mut rt.text.atlas);
    let scene = Scene::new(&rt.instances, &rt.text.atlas, &rt.images, (w, h), rt.clear_color())
        .srgb_blend(true)
        .fade_stops(rt.fade_stops());
    let mut pixels = vec![0u8; (w * h * 4) as usize];
    painter
        .paint(&scene, &mut Target::new(&mut pixels, w, h))
        .expect("CpuPainter paints offscreen frame");
    let lit = pixels
        .chunks_exact(4)
        .filter(|p| p[0] != 0 || p[1] != 0 || p[2] != 0 || p[3] != 0)
        .count();
    assert!(lit > 0, "expected non-empty rendered pixels");
    lit
}

fn main() {
    verify_companions();
    let lit = render_offscreen();
    println!("rune-ui consumer smoke ok: {lit} lit pixels");
}

#[cfg(test)]
mod tests {
    #[test]
    fn renders_offscreen_frame() {
        super::verify_companions();
        assert!(super::render_offscreen() > 0);
    }
}
EOF

if [ "$SKIP_VERIFY" -eq 0 ]; then
  echo "==> Verifying isolated consumer crate (cargo check + headless off-screen test)"
  CONSUMER_MANIFEST="$(to_host_path "$CONSUMER_DIR/Cargo.toml")"
  cargo check --manifest-path "$CONSUMER_MANIFEST"
  cargo test --manifest-path "$CONSUMER_MANIFEST" -- --nocapture
  cargo run --manifest-path "$CONSUMER_MANIFEST"
fi

# 7. Publish (ONLY when --publish is explicitly passed).
if [ "$DO_PUBLISH" -eq 0 ]; then
  printf '\n==> Dry run complete. Nothing was published to crates.io.\n'
  if [ "$AUTO_STAGE_DIR" -eq 1 ]; then
    printf '    Staged artifacts kept at: %s\n' "$STAGE_DIR"
  fi
  exit 0
fi

if [ -z "${CARGO_REGISTRY_TOKEN:-}" ]; then
  echo "error: --publish requires CARGO_REGISTRY_TOKEN to be set in the environment" >&2
  exit 1
fi

UA="rune-publish-crates (https://github.com/anomalyco/rune)"

crate_already_published() {
  local pkg="$1"
  local ver="$2"
  local code
  code="$(curl -sS -o /dev/null -w '%{http_code}' -A "$UA" "https://crates.io/api/v1/crates/${pkg}/${ver}" || echo "000")"
  [ "$code" = "200" ]
}

sparse_index_url() {
  local lower
  lower="$(printf '%s' "$1" | tr '[:upper:]' '[:lower:]')"
  local len="${#lower}"
  if [ "$len" -eq 1 ]; then
    printf 'https://index.crates.io/1/%s\n' "$lower"
  elif [ "$len" -eq 2 ]; then
    printf 'https://index.crates.io/2/%s\n' "$lower"
  elif [ "$len" -eq 3 ]; then
    printf 'https://index.crates.io/3/%s/%s\n' "${lower:0:1}" "$lower"
  else
    printf 'https://index.crates.io/%s/%s/%s\n' "${lower:0:2}" "${lower:2:2}" "$lower"
  fi
}

wait_for_index() {
  local pkg="$1"
  local ver="$2"
  local url
  url="$(sparse_index_url "$pkg")"
  local tries=0
  while [ "$tries" -lt 36 ]; do
    if curl -fsS -A "$UA" "$url" 2>/dev/null | grep -Fq "\"vers\":\"${ver}\""; then
      return 0
    fi
    tries=$((tries + 1))
    printf '    waiting for %s %s in crates.io index (%d/36)...\n' "$pkg" "$ver" "$tries"
    sleep 5
  done
  printf 'warning: %s %s not yet visible in sparse index after 180s; continuing\n' "$pkg" "$ver" >&2
}

compute_rate_limit_sleep() {
  local log_file="$1"
  local default_secs=615
  # crates.io 429 body often contains: "Please try again after <RFC 2822 date>."
  local after_str
  after_str="$(sed -n 's/.*Please try again after \([^.]*\).*/\1/p' "$log_file" | head -n 1 || true)"
  if [ -n "$after_str" ]; then
    local target_epoch now_epoch diff
    target_epoch="$(date -u -d "$after_str" +%s 2>/dev/null || date -u -j -f "%a, %d %b %Y %H:%M:%S %Z" "$after_str" +%s 2>/dev/null || echo "")"
    now_epoch="$(date -u +%s)"
    if [ -n "$target_epoch" ] && [ "$target_epoch" -gt "$now_epoch" ]; then
      diff=$((target_epoch - now_epoch + 15))
      if [ "$diff" -gt 0 ] && [ "$diff" -le 3600 ]; then
        printf '%s\n' "$diff"
        return 0
      fi
    fi
  fi
  printf '%s\n' "$default_secs"
}

printf '==> Publishing %d crates to crates.io in topological order\n' "$CRATE_COUNT"
idx=0
for entry in "${CRATES[@]}"; do
  idx=$((idx + 1))
  IFS='|' read -r _dir _repo_pkg pub_name _lib_name _lic <<< "$entry"

  if crate_already_published "$pub_name" "$VERSION"; then
    printf '  [%2d/%d] SKIP %s %s (already published on crates.io)\n' "$idx" "$CRATE_COUNT" "$pub_name" "$VERSION"
    continue
  fi

  attempt=0
  while :; do
    attempt=$((attempt + 1))
    pub_log="$(mktemp)"
    printf '  [%2d/%d] cargo publish -p %s (attempt %d)\n' "$idx" "$CRATE_COUNT" "$pub_name" "$attempt"
    rc=0
    cargo publish --manifest-path "$STAGE_MANIFEST_HOST" --no-verify --allow-dirty -p "$pub_name" >"$pub_log" 2>&1 || rc=$?
    cat "$pub_log"

    if [ "$rc" -eq 0 ]; then
      rm -f "$pub_log"
      wait_for_index "$pub_name" "$VERSION"
      break
    fi

    if grep -qi 'already uploaded\|already exists' "$pub_log"; then
      rm -f "$pub_log"
      printf '  [%2d/%d] SKIP %s %s (already uploaded)\n' "$idx" "$CRATE_COUNT" "$pub_name" "$VERSION"
      break
    fi

    if grep -qi '429\|Too Many Requests\|rate limit\|Please try again after' "$pub_log"; then
      if [ "$DO_WAIT" -eq 0 ]; then
        rm -f "$pub_log"
        echo "error: crates.io rate limit reached; re-run with --publish --wait (already-published crates are skipped)" >&2
        exit 1
      fi
      if [ "$attempt" -ge 20 ]; then
        rm -f "$pub_log"
        printf 'error: exceeded max rate-limit retries for %s\n' "$pub_name" >&2
        exit 1
      fi
      wait_secs="$(compute_rate_limit_sleep "$pub_log")"
      rm -f "$pub_log"
      printf '    rate limited by crates.io; sleeping %ss before retrying %s...\n' "$wait_secs" "$pub_name"
      sleep "$wait_secs"
      continue
    fi

    rm -f "$pub_log"
    printf 'error: cargo publish failed for %s (exit %d)\n' "$pub_name" "$rc" >&2
    exit "$rc"
  done
done

printf '\n==> Published all %d crates at %s (commit %s).\n' "$CRATE_COUNT" "$VERSION" "$SHORT_SHA"
