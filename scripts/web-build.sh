#!/usr/bin/env bash
# Run from the app's Cargo workspace. Produces a static, HTTPS-hostable folder.
set -euo pipefail
script_dir=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
usage="usage: web-build.sh PACKAGE [--example NAME] [--features LIST] [--no-default-features] [--out DIR] [--opt] [--opt-level z|s|3|none] [--opt-by brotli|raw] [--size] [--strip-panics] [--strip-debug-fmt] [--build-std] [--split] [--fast] [--instrument] [--profile FILE] [--keep GLOB] [--no-default-keep] [--max-chunk-bytes N] [--keep-chunks N] [--immutable] [--keep-releases N] [--precompress[=br,gz]] [--sw] [--size-report|--report] [--report-json] [--dev] [--watch] [--no-html] [--names] [--dual-gpu] [--webgl-feature FEATURE] [--webgl-lto fat|thin]"
print_help() {
    cat <<EOF
$usage

Options:
  --example NAME         Build Cargo example NAME instead of the default cdylib/bin target
  --features LIST        Pass --features LIST to cargo build
  --no-default-features  Pass --no-default-features to cargo build
  --out DIR              Output directory (default: target/web)
  --opt                  Run 1x wasm-opt -Oz and keep it only when it shrinks transfer
                         size (Brotli-11, or gzip-9 fallback; requires binaryen's
                         wasm-opt on PATH)
  --opt-level LEVEL      Force wasm-opt level per build (z, s, 3) or skip (none)
  --opt-by METRIC        Select optimization metric: brotli trials -Oz/-Os/-O3 and
                         unoptimized (~3x wasm-opt passes) for smallest Brotli output;
                         raw runs 1x -Oz and keeps the smaller raw byte count
  --size                 Size-optimized release preset: opt-level=z, fat LTO,
                         codegen-units=1, panic=abort, plus transfer-size-guarded 1x
                         wasm-opt -Oz and per-file esbuild JS minification when
                         available on PATH
  --strip-panics         Opt-in stable-toolchain pass: compile with --cfg rune_strip_panics
                         and --remap-path-prefix for the workspace root, then run
                         rune strip-panics before name stripping / wasm-opt to replace
                         diverging panic-entry bodies with a generic runepanic notifier +
                         unreachable, collapse dead formatting functions, and scrub
                         embedded .rs source paths (release-only, panic=abort)
  --strip-debug-fmt      With --strip-panics, also replace <T as core::fmt::Debug>::fmt
                         bodies with Ok(()) (empty output, like -Z fmt-debug=none)
  --build-std            Opt-in nightly build: rebuild std from source with
                         -Z build-std=std,panic_abort,
                         -Z build-std-features=optimize_for_size,
                         -Z unstable-options -C panic=immediate-abort, and
                         -Z location-detail=none (requires nightly rustc + rust-src)
  --split                Code-split build: relocs, rune split, main-only wasm-bindgen, shared
                         chunk-loader.js, and split-manifest.json (implies --size in release;
                         combine with --fast for quick release checks or --dev [--watch] for
                         web-dev builds with in-place cold-chunk hot-swapping)
  --fast                 Fast --split preset for checking chunk boundaries and loading: uses a
                         separate web-split-fast Cargo profile (opt-level=1, thin LTO,
                         codegen-units=16, panic=abort) and skips wasm-opt, esbuild, and
                         manifest Brotli-11 measurement by default (requires --split)
  --instrument           With --split, emit a servable single-module instrumented build using
                         the same relocs Cargo build as --split --profile; generated index.html
                         exposes window.__runeSplitProfile() returning RPROF v1 bytes
  --profile FILE         With --split, pass a recorded startup profile to rune split (repeatable;
                         RPROF v1 binary or text; unions multiple runs)
  --keep GLOB            With --split --profile, keep matching function names in main (repeatable)
  --no-default-keep      With --split --profile, disable built-in idle/cleanup keep rules
  --max-chunk-bytes N    With --split --profile, target max bytes per cold chunk (positive int)
  --stable-names         Pass --stable-names to rune split (symbol-hashed bridge exports for less
                         chunk churn across redeploys; split builds only)
  --keep-chunks N        Keep up to N previous split builds' content-addressed chunks on disk
                         when publishing over an existing folder (default: 0; split builds only)
  --immutable            Emit flat content-hashed entry/loader/manifest copies (for example
                         app.<hash16>.js and app_bg.<hash16>.wasm) and point generated index.html
                         at them so in-flight loads never mix JS and Wasm across deploys; implies
                         --keep-releases 1 unless --keep-releases is given (not with --watch)
  --keep-releases N      Keep up to N previous builds' content-addressed assets (hashed entries,
                         split chunks, side modules, snippets/, math/, i18n/, and their .br/.gz
                         siblings) on disk when publishing over an existing folder (default: 1
                         with --immutable, else 0)
  --precompress[=LIST]   Write .br (Brotli quality 11) and/or .gz (gzip level 9) siblings beside
                         every non-empty .wasm and every .js/.json asset >= 1024 bytes, and list
                         them under each entry's encodings in assets.json (default: br,gz)
  --sw                   Generate a precache service worker (sw.js) from assets.json and the
                         split manifest and register it from generated index.html (not with
                         --watch or --instrument)
  --size-report, --report
                         Print per-section and per-crate wasm byte breakdown (raw, gzip,
                         and brotli), using twiggy when installed or the built-in parser
  --report-json          Emit the size report as JSON (implies --size-report)
  --dev                  Fast unoptimized debug build (skips --opt and --size)
  --watch                Rebuild on workspace file changes and reload the page
  --no-html              Do not generate or update index.html
  --names                Keep the wasm function-name section in release builds
  --dual-gpu, --split-webgl
                         [deprecated] Compatibility shim emitting app and app-webgl variants
                         with runtime loader.js selection (composable with --split). The WebGL2
                         GPU renderer was retired; rune/webgl is a no-op alias and a single
                         build already falls back to CpuPainter when WebGPU is unavailable.
  --webgl-feature FEATURE
                         [deprecated] Cargo feature for the app-webgl variant (default: crate
                         webgl or rune/webgl; no-op since WebGL2 renderer retirement)
  --webgl-lto fat|thin   [deprecated] LTO mode for the app-webgl variant (default: thin under
                         --split --dual-gpu)
  -h, --help             Show this help message
EOF
}
if [[ ${1:-} == -h || ${1:-} == --help ]]; then
    print_help
    exit 0
fi
package=${1:?$usage}
shift
example=
out=target/web
opt=false
opt_level=
opt_level_explicit=false
opt_by=
size=false
strip_panics=false
strip_debug_fmt=false
build_std=false
split=false
split_fast=false
split_instrument=false
split_profiles=()
split_keeps=()
split_no_default_keep=false
split_max_chunk_bytes=
split_max_chunk_bytes_explicit=false
stable_names=false
keep_chunks=0
immutable=false
keep_releases=0
keep_releases_explicit=false
precompress=false
precompress_br=false
precompress_gz=false
sw=false
size_report=false
report_format=text
dev=false
watch=false
html=true
names=false
dual_gpu=false
webgl_feature=
webgl_lto=
# Cargo feature flags for the app's build, as cargo takes them: an app turns off for the web what
# a browser can't do.
features=()
while (($#)); do
    case "$1" in
        --example) example=${2:?--example needs a name}; shift 2 ;;
        --features) features+=(--features "${2:?--features needs a list}"); shift 2 ;;
        --no-default-features) features+=(--no-default-features); shift ;;
        --out) out=${2:?--out needs a directory}; shift 2 ;;
        --opt) opt=true; shift ;;
        --opt-level) opt_level=${2:?--opt-level needs a level (z|s|3|none)}; opt_level_explicit=true; shift 2 ;;
        --opt-level=*) opt_level=${1#--opt-level=}; opt_level_explicit=true; shift ;;
        --opt-by) opt_by=${2:?--opt-by needs a metric (brotli|raw)}; shift 2 ;;
        --opt-by=*) opt_by=${1#--opt-by=}; shift ;;
        --size) size=true; shift ;;
        --strip-panics) strip_panics=true; shift ;;
        --strip-debug-fmt) strip_debug_fmt=true; shift ;;
        --build-std) build_std=true; shift ;;
        --split) split=true; shift ;;
        --fast) split_fast=true; shift ;;
        --instrument) split_instrument=true; shift ;;
        --profile) split_profiles+=("${2:?--profile needs a file path}"); shift 2 ;;
        --profile=*) split_profiles+=("${1#--profile=}"); shift ;;
        --keep) split_keeps+=("${2:?--keep needs a glob pattern}"); shift 2 ;;
        --keep=*) split_keeps+=("${1#--keep=}"); shift ;;
        --no-default-keep) split_no_default_keep=true; shift ;;
        --max-chunk-bytes) split_max_chunk_bytes=${2:?--max-chunk-bytes needs a positive integer}; split_max_chunk_bytes_explicit=true; shift 2 ;;
        --max-chunk-bytes=*) split_max_chunk_bytes=${1#--max-chunk-bytes=}; split_max_chunk_bytes_explicit=true; shift ;;
        --stable-names) stable_names=true; shift ;;
        --keep-chunks) keep_chunks=${2:?--keep-chunks needs a non-negative integer}; shift 2 ;;
        --keep-chunks=*) keep_chunks=${1#--keep-chunks=}; shift ;;
        --immutable) immutable=true; shift ;;
        --keep-releases) keep_releases=${2:?--keep-releases needs a non-negative integer}; keep_releases_explicit=true; shift 2 ;;
        --keep-releases=*) keep_releases=${1#--keep-releases=}; keep_releases_explicit=true; shift ;;
        --precompress) precompress=true; precompress_br=true; precompress_gz=true; shift ;;
        --precompress=*)
            pc_spec=${1#--precompress=}
            if [[ -z $pc_spec || $pc_spec == ,* || $pc_spec == *, || $pc_spec == *,,* ]]; then
                echo "invalid --precompress: $pc_spec (expected br, gz, or br,gz)" >&2
                exit 2
            fi
            precompress=true
            precompress_br=false
            precompress_gz=false
            pc_items=()
            IFS=',' read -r -a pc_items <<< "$pc_spec"
            for pc_item in ${pc_items[@]+"${pc_items[@]}"}; do
                case "$pc_item" in
                    br) precompress_br=true ;;
                    gz) precompress_gz=true ;;
                    *) echo "invalid --precompress format: $pc_item (expected br, gz, or br,gz)" >&2; exit 2 ;;
                esac
            done
            if ! $precompress_br && ! $precompress_gz; then
                echo "invalid --precompress: $pc_spec (expected br, gz, or br,gz)" >&2
                exit 2
            fi
            shift
            ;;
        --sw) sw=true; shift ;;
        --size-report|--report|--size-report=text|--report=text) size_report=true; shift ;;
        --size-report=json|--report=json|--report-json) size_report=true; report_format=json; shift ;;
        --dev) dev=true; shift ;;
        --watch) watch=true; shift ;;
        --no-html) html=false; shift ;;
        --names) names=true; shift ;;
        --dual-gpu|--split-webgl) dual_gpu=true; shift ;;
        --webgl-feature) webgl_feature=${2:?--webgl-feature needs a feature name}; shift 2 ;;
        --webgl-lto) webgl_lto=${2:?--webgl-lto needs fat or thin}; shift 2 ;;
        --webgl-lto=*) webgl_lto=${1#--webgl-lto=}; shift ;;
        -h|--help) print_help; exit 0 ;;
        *) echo "unknown option: $1" >&2; echo "$usage" >&2; exit 2 ;;
    esac
done
if $opt_level_explicit; then
    case "$opt_level" in
        z|s|3|none) ;;
        *) echo "invalid --opt-level: $opt_level (expected z, s, 3, or none)" >&2; exit 2 ;;
    esac
fi
if [[ -n $opt_by && $opt_by != brotli && $opt_by != raw ]]; then
    echo "invalid --opt-by: $opt_by (expected brotli or raw)" >&2
    exit 2
fi
if [[ -n $opt_by ]] && $opt_level_explicit; then
    echo "--opt-by $opt_by cannot be combined with --opt-level" >&2
    exit 2
fi
if [[ -n $webgl_lto && $webgl_lto != fat && $webgl_lto != thin ]]; then
    echo "invalid --webgl-lto: $webgl_lto (expected fat or thin)" >&2
    exit 2
fi
if [[ ! $keep_chunks =~ ^[0-9]+$ ]]; then
    echo "invalid --keep-chunks: $keep_chunks (expected non-negative integer)" >&2
    exit 2
fi
if [[ ! $keep_releases =~ ^[0-9]+$ ]]; then
    echo "invalid --keep-releases: $keep_releases (expected non-negative integer)" >&2
    exit 2
fi
if $immutable && $watch; then
    echo "--immutable cannot be combined with --watch" >&2
    exit 2
fi
if $immutable && ! $keep_releases_explicit; then
    keep_releases=1
fi
if $split_fast && ! $split; then
    echo "--fast requires --split" >&2
    exit 2
fi
if $split_fast && $size; then
    echo "--fast cannot be combined with --size" >&2
    exit 2
fi
if $split_fast && $dev; then
    echo "--fast cannot be combined with --dev" >&2
    exit 2
fi
has_profile_opts=false
if (( ${#split_profiles[@]} > 0 || ${#split_keeps[@]} > 0 )) || $split_no_default_keep || $split_max_chunk_bytes_explicit; then
    has_profile_opts=true
fi
if $split_instrument && ! $split; then
    echo "--instrument requires --split" >&2
    exit 2
fi
if $has_profile_opts && ! $split; then
    echo "--profile, --keep, --no-default-keep, and --max-chunk-bytes require --split" >&2
    exit 2
fi
if $split_instrument && $has_profile_opts; then
    echo "--instrument cannot be combined with --profile, --keep, --no-default-keep, or --max-chunk-bytes" >&2
    exit 2
fi
if $split_instrument && $dual_gpu; then
    echo "--instrument cannot be combined with --dual-gpu" >&2
    exit 2
fi
if (( ${#split_profiles[@]} == 0 )) && $has_profile_opts; then
    echo "--keep, --no-default-keep, and --max-chunk-bytes require --profile <file>" >&2
    exit 2
fi
if $split_max_chunk_bytes_explicit && [[ ! $split_max_chunk_bytes =~ ^[1-9][0-9]*$ ]]; then
    echo "invalid --max-chunk-bytes: $split_max_chunk_bytes (expected positive integer)" >&2
    exit 2
fi
for keep_pat in ${split_keeps[@]+"${split_keeps[@]}"}; do
    if [[ -z $keep_pat ]]; then
        echo "--keep needs a non-empty glob pattern" >&2
        exit 2
    fi
done
for prof_path in ${split_profiles[@]+"${split_profiles[@]}"}; do
    if [[ -z $prof_path || ! -f $prof_path ]]; then
        echo "split profile not found: $prof_path" >&2
        exit 2
    fi
done
if $sw && $watch; then
    echo "--sw cannot be combined with --watch" >&2
    exit 2
fi
if $sw && $split_instrument; then
    echo "--sw cannot be combined with --instrument" >&2
    exit 2
fi
if $strip_debug_fmt && ! $strip_panics; then
    echo "--strip-debug-fmt requires --strip-panics" >&2
    exit 2
fi
if $strip_panics && $split_instrument; then
    echo "--strip-panics cannot be combined with --instrument" >&2
    exit 2
fi
if $strip_panics && $dev; then
    echo "--strip-panics is release-only and cannot be combined with --dev" >&2
    exit 2
fi
if $strip_panics && [[ ${CARGO_PROFILE_RELEASE_PANIC:-} == unwind ]]; then
    echo "--strip-panics requires panic=abort and cannot be combined with CARGO_PROFILE_RELEASE_PANIC=unwind" >&2
    exit 2
fi
if $build_std && $dev; then
    echo "--build-std is release-only and cannot be combined with --dev" >&2
    exit 2
fi
# Build with the toolchain's own cargo rather than a `cargo` wrapper on PATH, which may run
# the build on another machine and leave no wasm here. Set CARGO to choose a cargo binary.
cargo=${CARGO:-$(rustup which cargo 2>/dev/null || command -v cargo)}
cargo=${cargo%$'\r'}
# Calling the toolchain's cargo directly skips rustup's proxy, so pin the toolchain for the
# rustc it runs too: build scripts compile outside the repo, where rust-toolchain.toml can't reach.
if [[ -z ${RUSTUP_TOOLCHAIN:-} ]] && toolchain=$(rustup show active-toolchain 2>/dev/null); then
    toolchain=${toolchain%$'\r'}
    export RUSTUP_TOOLCHAIN=${toolchain%% *}
fi
build_std_cargo_args=()
build_std_rustflags=""
if $build_std; then
    rustc_bin=${RUSTC:-}
    if [[ -z $rustc_bin ]]; then
        cargo_dir=$(dirname -- "$cargo")
        if [[ -x "$cargo_dir/rustc" ]]; then
            rustc_bin="$cargo_dir/rustc"
        else
            rustc_bin=$(rustup which rustc 2>/dev/null || command -v rustc || true)
        fi
    fi
    rustc_bin=${rustc_bin%$'\r'}
    if [[ -z $rustc_bin ]]; then
        echo "error: --build-std requires a nightly rustc (rustc not found on PATH)" >&2
        exit 2
    fi
    rustc_release=$("$rustc_bin" -vV 2>/dev/null | sed -n 's/^release: //p' | tr -d '\r' || true)
    case "$rustc_release" in
        *-nightly*) ;;
        *)
            echo "error: --build-std requires a nightly rustc (active: ${rustc_release:-unknown}); run with RUSTUP_TOOLCHAIN=nightly or rustup run nightly" >&2
            exit 2
            ;;
    esac
    rustc_sysroot=$("$rustc_bin" --print sysroot 2>/dev/null | tr -d '\r' || true)
    if [[ -z $rustc_sysroot || ! -f "$rustc_sysroot/lib/rustlib/src/rust/library/std/Cargo.toml" ]]; then
        echo "error: --build-std requires the rust-src component (not found under ${rustc_sysroot:-<unknown-sysroot>}/lib/rustlib/src/rust); install it with: rustup component add rust-src --toolchain nightly" >&2
        exit 2
    fi
    # Current nightly rejects `-Z build-std-features=panic_immediate_abort` in
    # `core/src/panicking.rs`; immediate-abort is selected via `-C panic=immediate-abort`.
    build_std_cargo_args+=(-Z build-std=std,panic_abort -Z build-std-features=optimize_for_size)
    build_std_rustflags="-Z unstable-options -C panic=immediate-abort -Z location-detail=none"
fi
# Run `python3` and strip CR bytes from text stdout (native Windows Python under Git Bash).
# Call `python3` directly (not `command python3`) so caller-defined shell functions still apply.
py_lf() {
    python3 "$@" | tr -d '\r'
}
meta=$("$cargo" metadata --format-version 1 --no-deps)
selection=$(py_lf -c '
import json,sys
m=json.load(sys.stdin); p=next((p for p in m["packages"] if p["name"]==sys.argv[1]),None)
if p is None: sys.exit("package is not a workspace member")
targets=[t for t in p["targets"] if "example" in t["kind"] and t["name"]==sys.argv[2]] if sys.argv[2] else [t for t in p["targets"] if "cdylib" in t["crate_types"]]
if not targets and not sys.argv[2]: targets=[t for t in p["targets"] if "bin" in t["kind"]]
if len(targets)!=1: sys.exit("select one cdylib, binary, or --example target")
t=targets[0]
print(m["workspace_root"]); print(m["target_directory"]); print(t["name"])
print("example" if sys.argv[2] else "lib" if "cdylib" in t["crate_types"] else "bin")
' "$package" "$example" <<< "$meta")
root=$(sed -n '1p' <<< "$selection")
target=$(sed -n '2p' <<< "$selection")
name=$(sed -n '3p' <<< "$selection")
kind=$(sed -n '4p' <<< "$selection")
if $dev; then
    # The debug profile without debug info, with dependencies at opt-level 1: an edit rebuilds
    # only this package, unoptimized, while Rune and the rest stay fast at run time.
    profile=web-dev
    build=(--profile web-dev --config 'profile.web-dev.inherits="dev"' --config 'profile.web-dev.debug=0'
        --config 'profile.web-dev.package."*".opt-level=1')
    # `"*"` covers only non-members, so name the workspace members this package depends on.
    while IFS= read -r member; do
        member=${member%$'\r'}
        [[ -n $member ]] && build+=(--config "profile.web-dev.package.\"$member\".opt-level=1")
    done < <(py_lf -c '
import json,sys
m=json.load(sys.stdin); by={p["name"]:p for p in m["packages"]}
todo=[sys.argv[1]]; seen=set()
while todo:
    for d in by[todo.pop()]["dependencies"]:
        if d.get("path") and d["name"] in by and d["name"] not in seen and d["kind"] is None:
            seen.add(d["name"]); todo.append(d["name"])
print("\n".join(sorted(seen - {sys.argv[1]})))
' "$package" <<< "$meta")
    opt=false
    if $size; then
        echo "note: --size ignored with --dev" >&2
        size=false
    fi
    if $opt_level_explicit || [[ -n $opt_by ]]; then
        echo "note: --opt-level/--opt-by ignored with --dev" >&2
        opt_level=
        opt_level_explicit=false
        opt_by=
    fi
elif $split_fast; then
    # Separate release-derived profile for fast --split chunk checks without thrashing the
    # release cache or paying for fat LTO / single-CGU codegen.
    profile=web-split-fast
    build=(
        --profile web-split-fast
        --config 'profile.web-split-fast.inherits="release"'
        --config 'profile.web-split-fast.opt-level=1'
        --config 'profile.web-split-fast.lto="thin"'
        --config 'profile.web-split-fast.codegen-units=16'
        --config 'profile.web-split-fast.panic="abort"'
        --config 'profile.web-split-fast.debug=0'
        --config 'profile.web-split-fast.strip="debuginfo"'
    )
    export RUSTFLAGS="${RUSTFLAGS:-} --remap-path-prefix=$HOME=/home --remap-path-prefix=${CARGO_HOME:-$HOME/.cargo}=/cargo"
else
    profile=release
    build=(--release)
    if $size || $split; then
        # Size-optimized release preset: smallest wasm at the cost of slower LTO/codegen.
        export CARGO_PROFILE_RELEASE_OPT_LEVEL=${CARGO_PROFILE_RELEASE_OPT_LEVEL:-z} \
            CARGO_PROFILE_RELEASE_LTO=${CARGO_PROFILE_RELEASE_LTO:-fat} \
            CARGO_PROFILE_RELEASE_CODEGEN_UNITS=${CARGO_PROFILE_RELEASE_CODEGEN_UNITS:-1} \
            CARGO_PROFILE_RELEASE_PANIC=${CARGO_PROFILE_RELEASE_PANIC:-abort} \
            CARGO_PROFILE_RELEASE_DEBUG=${CARGO_PROFILE_RELEASE_DEBUG:-0} \
            CARGO_PROFILE_RELEASE_STRIP=${CARGO_PROFILE_RELEASE_STRIP:-debuginfo}
    else
        # Defaults for size; set any of these to override, e.g. CARGO_PROFILE_RELEASE_LTO=fat for a smaller, slower build.
        export CARGO_PROFILE_RELEASE_OPT_LEVEL=${CARGO_PROFILE_RELEASE_OPT_LEVEL:-s} \
            CARGO_PROFILE_RELEASE_LTO=${CARGO_PROFILE_RELEASE_LTO:-thin} \
            CARGO_PROFILE_RELEASE_CODEGEN_UNITS=${CARGO_PROFILE_RELEASE_CODEGEN_UNITS:-1} \
            CARGO_PROFILE_RELEASE_DEBUG=${CARGO_PROFILE_RELEASE_DEBUG:-0} \
            CARGO_PROFILE_RELEASE_STRIP=${CARGO_PROFILE_RELEASE_STRIP:-debuginfo}
    fi
    # Panic messages carry source paths; keep the builder's home folder out of a wasm meant for the public.
    # rustc applies the last matching prefix, so the narrower cargo home comes after the home folder.
    export RUSTFLAGS="${RUSTFLAGS:-} --remap-path-prefix=$HOME=/home --remap-path-prefix=${CARGO_HOME:-$HOME/.cargo}=/cargo"
fi
strip_panics_rustflags=""
if $strip_panics; then
    export CARGO_PROFILE_RELEASE_PANIC=${CARGO_PROFILE_RELEASE_PANIC:-abort}
    strip_panics_rustflags="--cfg rune_strip_panics --remap-path-prefix=$root=/rune"
fi
has_rune_cli_member=false
if $split || $strip_panics; then
    has_rune_cli_member=$(py_lf -c 'import json,sys; m=json.load(sys.stdin); print("true" if any(p["name"]=="rune-cli" for p in m["packages"]) else "false")' <<< "$meta")
    has_rune_cli_member=${has_rune_cli_member%$'\r'}
fi
args=(--lib)
artifact="$target/wasm32-unknown-unknown/$profile/${name//-/_}.wasm"
if [[ $kind == example ]]; then args=(--example "$name"); artifact="$target/wasm32-unknown-unknown/$profile/examples/$name.wasm"; fi
if [[ $kind == bin ]]; then args=(--bin "$name"); artifact="$target/wasm32-unknown-unknown/$profile/$name.wasm"; fi
version=$(py_lf -c 'import sys,tomllib; print(next(p["version"] for p in tomllib.load(open(sys.argv[1],"rb"))["package"] if p["name"]=="wasm-bindgen"))' "$root/Cargo.lock")
if ! command -v wasm-bindgen >/dev/null || [[ $(wasm-bindgen --version | tr -d '\r') != "wasm-bindgen $version" ]]; then
    echo "Install the matching CLI: cargo install wasm-bindgen-cli --version $version --locked" >&2
    exit 2
fi
marker='<!-- generated by rune web-build.sh: delete this line to keep your own edits -->'

file_sha256_16() {
    local hash
    hash=$(py_lf -c 'import hashlib, pathlib, sys; print(hashlib.sha256(pathlib.Path(sys.argv[1]).read_bytes()).hexdigest()[:16])' "$1") || return 1
    printf '%s\n' "${hash%$'\r'}"
}

collect_inline_wasm_probes() {
    local loader_src=$1 wasm_features_json=${2:-$DEFAULT_WASM_FEATURES_JSON} out_val
    out_val=$(py_lf - "$loader_src" "$wasm_features_json" <<'PY'
import json, pathlib, re, sys

src = pathlib.Path(sys.argv[1]).read_text(encoding="utf-8")
features = json.loads(sys.argv[2])
if not isinstance(features, list):
    print("null")
    sys.exit(0)
block = re.search(r"export const WASM_FEATURE_PROBES = Object\.freeze\(\{([\s\S]*?)\}\);", src)
if not block:
    sys.exit(f"missing WASM_FEATURE_PROBES in {sys.argv[1]}")
probes = {}
for m in re.finditer(r"'([^']+)':\s*wasmModule\(([\s\S]*?)\)", block.group(1)):
    probes[m.group(1)] = [int(tok, 0) for tok in re.findall(r"0x[0-9a-fA-F]+|\d+", m.group(2))]
selected = []
for feat in features:
    if not isinstance(feat, str) or feat not in probes:
        print("null")
        sys.exit(0)
    selected.append(probes[feat])
print(json.dumps(selected, separators=(",", ":")))
PY
) || return 1
    printf '%s\n' "${out_val%$'\r'}"
}

entry_url() {
    local stem=$1 ext=$2 hash=$3
    if $immutable; then
        printf './%s.%s.%s\n' "$stem" "$hash" "$ext"
    else
        printf './%s.%s?v=%s\n' "$stem" "$ext" "$hash"
    fi
}

stage_immutable_entries() {
    local dir=$1 name stem ext hash enc
    for name in app.js app_bg.wasm app-webgl.js app-webgl_bg.wasm loader.js chunk-loader.js split-manifest.json split-manifest-webgl.json; do
        [[ -f "$dir/$name" ]] || continue
        stem=${name%.*}
        ext=${name##*.}
        hash=$(file_sha256_16 "$dir/$name") || return 1
        cp "$dir/$name" "$dir/${stem}.${hash}.${ext}" || return 1
        for enc in br gz; do
            if [[ -f "$dir/${name}.${enc}" ]]; then
                cp "$dir/${name}.${enc}" "$dir/${stem}.${hash}.${ext}.${enc}" || return 1
            fi
        done
    done
}

write_html() {
    local wasm_features_json=${1:-${build_wasm_features:-$DEFAULT_WASM_FEATURES_JSON}}
    local reload='' import='' load='' preload=''
    if $dual_gpu; then
        if $watch; then
            reload='<script src="reload.js"></script>'
            load="const v = Date.now(); const { bootRune } = await import('./loader.js?v=' + v); await bootRune({ cacheBust: v });"
        else
            local loader_hash gpu_js_hash gpu_wasm_hash gl_js_hash gl_wasm_hash
            local chunk_loader_hash='' gpu_manifest_hash='' gl_manifest_hash=''
            local preload_links preload_map preload_script
            loader_hash=$(file_sha256_16 "$out/loader.js") || return 1
            gpu_js_hash=$(file_sha256_16 "$out/app.js") || return 1
            gpu_wasm_hash=$(file_sha256_16 "$out/app_bg.wasm") || return 1
            gl_js_hash=$(file_sha256_16 "$out/app-webgl.js") || return 1
            gl_wasm_hash=$(file_sha256_16 "$out/app-webgl_bg.wasm") || return 1
            local loader_url gpu_js_url gpu_wasm_url gl_js_url gl_wasm_url
            loader_url=$(entry_url loader js "$loader_hash")
            gpu_js_url=$(entry_url app js "$gpu_js_hash")
            gpu_wasm_url=$(entry_url app_bg wasm "$gpu_wasm_hash")
            gl_js_url=$(entry_url app-webgl js "$gl_js_hash")
            gl_wasm_url=$(entry_url app-webgl_bg wasm "$gl_wasm_hash")
            preload_links="<link rel=\"modulepreload\" href=\"${loader_url}\">"
            if $split; then
                local chunk_loader_url gpu_manifest_url gl_manifest_url
                chunk_loader_hash=$(file_sha256_16 "$out/chunk-loader.js") || return 1
                gpu_manifest_hash=$(file_sha256_16 "$out/split-manifest.json") || return 1
                gl_manifest_hash=$(file_sha256_16 "$out/split-manifest-webgl.json") || return 1
                chunk_loader_url=$(entry_url chunk-loader js "$chunk_loader_hash")
                gpu_manifest_url=$(entry_url split-manifest json "$gpu_manifest_hash")
                gl_manifest_url=$(entry_url split-manifest-webgl json "$gl_manifest_hash")
                preload_links="${preload_links}
<link rel=\"modulepreload\" href=\"${chunk_loader_url}\">"
                preload_map="{webgpu:{js:'${gpu_js_url}',wasm:'${gpu_wasm_url}',manifest:'${gpu_manifest_url}'},webgl:{js:'${gl_js_url}',wasm:'${gl_wasm_url}',manifest:'${gl_manifest_url}'}}"
            else
                preload_map="{webgpu:{js:'${gpu_js_url}',wasm:'${gpu_wasm_url}'},webgl:{js:'${gl_js_url}',wasm:'${gl_wasm_url}'}}"
            fi
            local wasm_probes_js
            wasm_probes_js=$(collect_inline_wasm_probes "$script_dir/web-loader.mjs" "$wasm_features_json") || return 1
            preload_script="<script>(()=>{try{const w=typeof WebAssembly==='object'?WebAssembly:null;if(!w||typeof w.validate!=='function'||typeof w.compile!=='function'||typeof w.instantiate!=='function'||typeof w.Module!=='function')return;const h=[0,97,115,109,1,0,0,0],u=new Uint8Array(h);if(w.validate(u)!==true)return;new w.Module(u);const ps=${wasm_probes_js};if(!Array.isArray(ps))return;for(const p of ps){if(w.validate(new Uint8Array(h.concat(p)))!==true)return;}}catch{return;}let v='';try{const r=(new URLSearchParams(location.search).get('renderer')||'').trim().toLowerCase();if(r==='webgl'||r==='webgl2')v='webgl';else if(r==='webgpu')v='webgpu';}catch{}if(!v){try{if(sessionStorage.getItem('rune:gpu-fallback-webgl')==='1')v='webgl';}catch{}}if(!v){let g;try{g=navigator&&navigator.gpu;}catch{}if(!g||typeof g.requestAdapter!=='function')v='webgl';else{try{const l=localStorage.getItem('rune:last-gpu-variant');if(l==='webgl'||l==='webgpu')v=l;}catch{}if(!v)v='webgpu';}}const m=(${preload_map})[v];const d=document.head||document.documentElement;if(!m||!d)return;const add=(r,href,a)=>{const e=document.createElement('link');e.rel=r;e.href=href;if(a){e.as=a;e.crossOrigin='anonymous';}d.appendChild(e);};add('modulepreload',m.js);add('preload',m.wasm,'fetch');if(m.manifest)add('preload',m.manifest,'fetch');})();</script>"
            preload="${preload_links}
${preload_script}"
            import="import { bootRune } from '${loader_url}';"
            load="await bootRune();"
        fi
    elif $split && $split_instrument; then
        if $watch; then
            reload='<script src="reload.js"></script>'
            load="const v = Date.now(); const [{ default: init }, { captureSplitProfile }] = await Promise.all([import('./app.js?v=' + v), import('./chunk-loader.js?v=' + v)]); let resolveMain; const mainReady = new Promise((r) => { resolveMain = r; }); window.__runeSplitChunks ??= () => []; window.__runeSplitPrefetch ??= () => Promise.resolve(); window.__runeSplitLoad ??= async () => ({ exports: await mainReady, buildId: '0000000000000000' }); const mainExports = await init({ module_or_path: './app_bg.wasm?v=' + v }); resolveMain(mainExports); window.__runeSplitProfile = () => captureSplitProfile(mainExports);"
        else
            local js_hash wasm_hash chunk_loader_hash
            local js_url wasm_url chunk_loader_url
            js_hash=$(file_sha256_16 "$out/app.js") || return 1
            wasm_hash=$(file_sha256_16 "$out/app_bg.wasm") || return 1
            chunk_loader_hash=$(file_sha256_16 "$out/chunk-loader.js") || return 1
            js_url=$(entry_url app js "$js_hash")
            wasm_url=$(entry_url app_bg wasm "$wasm_hash")
            chunk_loader_url=$(entry_url chunk-loader js "$chunk_loader_hash")
            preload="<link rel=\"modulepreload\" href=\"${js_url}\">
<link rel=\"modulepreload\" href=\"${chunk_loader_url}\">
<link rel=\"preload\" as=\"fetch\" href=\"${wasm_url}\" crossorigin>"
            import="import init from '${js_url}';
import { captureSplitProfile } from '${chunk_loader_url}';"
            load="let resolveMain;
    const mainReady = new Promise((r) => { resolveMain = r; });
    window.__runeSplitChunks ??= () => [];
    window.__runeSplitPrefetch ??= () => Promise.resolve();
    window.__runeSplitLoad ??= async () => ({ exports: await mainReady, buildId: '${wasm_hash}' });
    const mainExports = await init({ module_or_path: '${wasm_url}' });
    resolveMain(mainExports);
    window.__runeSplitProfile = () => captureSplitProfile(mainExports);"
        fi
    elif $split; then
        if $watch; then
            reload='<script src="reload.js"></script>'
            if $dev; then
                load="const v = Date.now(); const { createSplitLoader } = await import('./chunk-loader.js?v=' + v); let splitLoader = createSplitLoader({ manifestUrl: './split-manifest.json?v=' + v, cacheBust: v }); const [{ default: init }, mainModule] = await Promise.all([import('./app.js?v=' + v), splitLoader.compileMain('./app_bg.wasm?v=' + v), splitLoader.getManifest()]); const mainExports = await init({ module_or_path: mainModule }); splitLoader.bindMain(mainExports, { mainModule });
    globalThis.__runeDevReload = async (stamp) => {
        const next = encodeURIComponent(String(stamp).trim() || String(Date.now()));
        const manifestUrl = './split-manifest.json?v=' + next;
        if (typeof splitLoader.hotSwap === 'function' && typeof globalThis.__runeDevRebuild === 'function') {
            try {
                const swapped = await splitLoader.hotSwap(manifestUrl, { cacheBust: next });
                if (swapped && swapped.swapped && globalThis.__runeDevRebuild(swapped.buildId) === true) return true;
            } catch {}
        }
        if (typeof globalThis.__runeDevTeardown !== 'function') return false;
        const wasmUrl = './app_bg.wasm?v=' + next;
        const [{ createSplitLoader: nextCreate }, { default: nextInit }, nextManifest, nextMainModule] = await Promise.all([
            import('./chunk-loader.js?v=' + next),
            import('./app.js?v=' + next),
            fetch(manifestUrl, { cache: 'no-store' }).then((r) => { if (!r.ok) throw new Error('HTTP ' + r.status); return r.json(); }),
            (typeof WebAssembly !== 'undefined' && typeof WebAssembly.compileStreaming === 'function' && typeof fetch === 'function')
                ? Promise.resolve().then(() => WebAssembly.compileStreaming(fetch(wasmUrl, { cache: 'no-store' }))).catch(() => null)
                : Promise.resolve(null),
        ]);
        try { globalThis.__runeDevSave?.(); } catch {}
        if (!(await globalThis.__runeDevTeardown())) return false;
        splitLoader.destroy();
        const nextLoader = nextCreate({ manifest: nextManifest, manifestUrl, cacheBust: next });
        const compiledMain = nextMainModule ?? await nextLoader.compileMain(wasmUrl);
        const nextExports = await nextInit({ module_or_path: compiledMain });
        nextLoader.bindMain(nextExports, { mainModule: compiledMain });
        splitLoader = nextLoader;
        return true;
    };"
            else
                load="const v = Date.now(); const { createSplitLoader } = await import('./chunk-loader.js?v=' + v); const splitLoader = createSplitLoader({ manifestUrl: './split-manifest.json?v=' + v, cacheBust: v }); const [{ default: init }, mainModule] = await Promise.all([import('./app.js?v=' + v), splitLoader.compileMain('./app_bg.wasm?v=' + v), splitLoader.getManifest()]); const mainExports = await init({ module_or_path: mainModule }); splitLoader.bindMain(mainExports, { mainModule });"
            fi
        else
            local js_hash wasm_hash chunk_loader_hash manifest_hash
            local js_url wasm_url chunk_loader_url manifest_url
            js_hash=$(file_sha256_16 "$out/app.js") || return 1
            wasm_hash=$(file_sha256_16 "$out/app_bg.wasm") || return 1
            chunk_loader_hash=$(file_sha256_16 "$out/chunk-loader.js") || return 1
            manifest_hash=$(file_sha256_16 "$out/split-manifest.json") || return 1
            js_url=$(entry_url app js "$js_hash")
            wasm_url=$(entry_url app_bg wasm "$wasm_hash")
            chunk_loader_url=$(entry_url chunk-loader js "$chunk_loader_hash")
            manifest_url=$(entry_url split-manifest json "$manifest_hash")
            preload="<link rel=\"modulepreload\" href=\"${js_url}\">
<link rel=\"modulepreload\" href=\"${chunk_loader_url}\">
<link rel=\"preload\" as=\"fetch\" href=\"${wasm_url}\" crossorigin>
<link rel=\"preload\" as=\"fetch\" href=\"${manifest_url}\" crossorigin>"
            import="import init from '${js_url}';
import { createSplitLoader } from '${chunk_loader_url}';
const splitLoader = createSplitLoader({ manifestUrl: '${manifest_url}' });"
            load="const [mainModule] = await Promise.all([
        splitLoader.compileMain('${wasm_url}'),
        splitLoader.getManifest(),
    ]);
    const mainExports = await init({ module_or_path: mainModule });
    splitLoader.bindMain(mainExports, { mainModule });"
        fi
    elif $watch; then
        reload='<script src="reload.js"></script>'
        if $dev; then
            load="const v = Date.now(); const { default: init } = await import('./app.js?v=' + v); await init({ module_or_path: './app_bg.wasm?v=' + v });
    globalThis.__runeDevReload = async (stamp) => {
        if (typeof globalThis.__runeDevTeardown !== 'function') return false;
        const next = encodeURIComponent(String(stamp).trim() || String(Date.now()));
        const wasmUrl = './app_bg.wasm?v=' + next;
        const [{ default: nextInit }, moduleOrPath] = await Promise.all([
            import('./app.js?v=' + next),
            (typeof WebAssembly !== 'undefined' && typeof WebAssembly.compileStreaming === 'function' && typeof fetch === 'function')
                ? Promise.resolve().then(() => WebAssembly.compileStreaming(fetch(wasmUrl, { cache: 'no-store' }))).catch(() => wasmUrl)
                : Promise.resolve(wasmUrl),
        ]);
        try { globalThis.__runeDevSave?.(); } catch {}
        if (!(await globalThis.__runeDevTeardown())) return false;
        await nextInit({ module_or_path: moduleOrPath });
        return true;
    };"
        else
            load="const v = Date.now(); const { default: init } = await import('./app.js?v=' + v); await init({ module_or_path: './app_bg.wasm?v=' + v });"
        fi
    else
        local js_hash wasm_hash js_url wasm_url
        js_hash=$(file_sha256_16 "$out/app.js") || return 1
        wasm_hash=$(file_sha256_16 "$out/app_bg.wasm") || return 1
        js_url=$(entry_url app js "$js_hash")
        wasm_url=$(entry_url app_bg wasm "$wasm_hash")
        import="import init from '${js_url}';"
        load="await init({ module_or_path: '${wasm_url}' });"
    fi
    {
        cat <<HTML
<!doctype html>
$marker
<html lang="en">
<meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1,viewport-fit=cover">
<meta name="color-scheme" content="light dark">
<title>Rune</title>
HTML
        if [[ -n $preload ]]; then
            printf '%s\n' "$preload"
        fi
        cat <<HTML
<style>html,body{margin:0;width:100%;height:100%;overflow:hidden;overscroll-behavior:none;touch-action:pinch-zoom}#status{font:16px system-ui;padding:24px}:focus-visible{outline:2px solid var(--rune-focus,Highlight);outline-offset:2px}</style>
<main id="status" aria-live="polite">Loading…</main>
$reload
<script type="module">
$import
try {
    $load
    document.querySelector('#status').remove();
} catch (error) {
    document.querySelector('#status').textContent = String(error);
    console.error(error);
}
HTML
        if $sw; then
            cat <<'HTML'
if ('serviceWorker' in navigator) {
    navigator.serviceWorker.register('./sw.js', { updateViaCache: 'none' }).catch((error) => console.warn('Service worker registration failed:', error));
}
HTML
        fi
        cat <<HTML
</script>
</html>
HTML
    } > "$out/.index.html.tmp.$$" || { rm -f "$out/.index.html.tmp.$$"; return 1; }
    python3 -c 'import os,sys; os.replace(sys.argv[1], sys.argv[2])' "$out/.index.html.tmp.$$" "$out/index.html" || { rm -f "$out/.index.html.tmp.$$"; return 1; }
}

# Rune's default fonts embed Inter cut to Latin, Greek and Cyrillic text and fetch the full faces from beside
# app.js once the first frame is up. Locate them in the build's dep-info first (normalizing Windows backslashes
# and Make-escaped spaces); Cargo omits non-path (git/registry) crates from dep-info, so fall back to following
# the package's resolved dependencies in cargo metadata when dep-info has no match.
copy_inter_faces() {
    local dep=$1 dest=$2 cut= dir= has_dep=0 need_meta=1 full_meta= face=
    local faces=(Inter-Regular.ttf Inter-Medium.ttf Inter-SemiBold.ttf)
    if [[ -f $dep ]]; then
        has_dep=1
        cut=$(awk '
            {
                gsub(/\r$/, "")
                gsub(/\\ /, "\034")
                gsub(/\\/, "/")
                n = split($0, a, /[ \t]+/)
                for (i = 1; i <= n; i++) {
                    gsub(/\034/, " ", a[i])
                    sub(/:$/, "", a[i])
                    if (a[i] ~ /(^|\/)assets\/web\/first\/Inter-Regular\.ttf$/) {
                        print a[i]
                        exit
                    }
                }
            }
        ' "$dep") || return 1
        cut=${cut%$'\r'}
        if [[ -n $cut ]]; then
            dir=${cut%/first/Inter-Regular.ttf}
        fi
    fi
    if [[ -z $dir && $has_dep == 1 && -f "${root:-}/Cargo.lock" ]]; then
        # Dep-info already covers every path dependency. Only fall back to `cargo metadata` when
        # the lockfile contains a non-path (git/registry) `rune-text`/`rune-ui-text` or
        # `rune`/`rune-ui` crate; otherwise `cargo metadata` tries to resolve unrelated workspace
        # members whose crates were never fetched.
        need_meta=$(py_lf -c '
import sys, tomllib
pkgs = tomllib.load(open(sys.argv[1], "rb")).get("package", [])
font_pkgs = {"rune-text-fonts", "rune-ui-text-fonts", "rune-text", "rune-ui-text", "rune", "rune-ui"}
print("1" if any(p.get("name") in font_pkgs and p.get("source") for p in pkgs) else "0")
' "$root/Cargo.lock") || return 1
        need_meta=${need_meta%$'\r'}
    fi
    if [[ -z $dir && $need_meta == 1 ]]; then
        local meta_args=(--format-version 1 --filter-platform wasm32-unknown-unknown)
        if (( ${#features[@]} )); then
            local pkg_manifest
            pkg_manifest=$(py_lf -c '
import json, sys
m = json.load(sys.stdin)
p = next((p for p in m["packages"] if p["name"] == sys.argv[1]), None)
if p is not None and p.get("manifest_path"):
    sys.stdout.write(p["manifest_path"])
' "$package" <<< "$meta") || return 1
            pkg_manifest=${pkg_manifest%$'\r'}
            [[ -n $pkg_manifest ]] && meta_args+=(--manifest-path "$pkg_manifest")
            meta_args+=("${features[@]}")
        fi
        if ! full_meta=$("$cargo" metadata "${meta_args[@]}" --offline 2>/dev/null); then
            if ! full_meta=$("$cargo" metadata "${meta_args[@]}"); then
                echo "failed to locate Rune Inter faces: cargo metadata failed" >&2
                return 1
            fi
        fi
        dir=$(py_lf -c '
import json, os, sys
m = json.load(sys.stdin)
pkg_name, kind, has_dep, root_dir = sys.argv[1], sys.argv[2], sys.argv[3] == "1", sys.argv[4]
pkgs = {p["id"]: p for p in m["packages"]}
members = set(m.get("workspace_members", []))
root = next((p["id"] for p in m["packages"] if p["id"] in members and p["name"] == pkg_name), None)
if root is None:
    root = next((p["id"] for p in m["packages"] if p["name"] == pkg_name), None)
if root is None:
    sys.exit(f"failed to locate Rune Inter faces: package {pkg_name!r} not in cargo metadata")
resolve = m.get("resolve") or {}
nodes = {n["id"]: n for n in resolve.get("nodes", [])}
if root not in nodes:
    sys.exit(f"failed to locate Rune Inter faces: package {pkg_name!r} missing from resolve graph")
seen, todo, text_pkgs, rune_pkgs = {root}, [root], [], []
while todo:
    cur = todo.pop()
    node = nodes.get(cur)
    if node is None:
        continue
    name = pkgs[cur]["name"]
    if name in ("rune-text-fonts", "rune-ui-text-fonts", "rune-text", "rune-ui-text"):
        text_pkgs.append((pkgs[cur], node))
    elif name in ("rune", "rune-ui"):
        rune_pkgs.append((pkgs[cur], node))
    allow_dev = cur == root and kind == "example"
    for dep in node.get("deps", []):
        kinds = dep.get("dep_kinds") or [{"kind": None}]
        if not any(dk.get("kind") is None or (allow_dev and dk.get("kind") == "dev") for dk in kinds):
            continue
        pid = dep["pkg"]
        if pid not in seen and pid in pkgs:
            seen.add(pid)
            todo.append(pid)
def web_dir(pkg):
    parts = pkg["manifest_path"].replace("\\", "/").rsplit("/", 1)
    return (parts[0] + "/assets/web") if len(parts) == 2 else "assets/web"
def has_web_dir(d):
    return os.path.isdir(d) or (bool(root_dir) and os.path.isdir(os.path.join(root_dir, d)))
def with_embedded(entries):
    return [p for p, n in entries if any(f in n.get("features", []) for f in ("embedded-fonts", "embedded-sans")) and not (has_dep and p.get("source") is None)]
text_embedded = with_embedded(text_pkgs)
rune_embedded = with_embedded(rune_pkgs)
# Prefer rune-text-fonts / rune-ui-text-fonts (or legacy rune-text / rune-ui-text) with crate-local assets/web (present in git, versioned vendor
# directories, and crates.io tarballs); fall back to rune / rune-ui if needed.
text_dirs = {web_dir(p) for p in text_embedded if has_web_dir(web_dir(p))}
if text_dirs:
    dirs = text_dirs
elif text_embedded and not rune_embedded:
    dirs = {web_dir(p) for p in text_embedded}
else:
    dirs = {web_dir(p) for p in rune_embedded}
if not dirs:
    sys.exit(0)
if len(dirs) != 1:
    sys.exit("failed to locate Rune Inter faces: multiple rune packages with embedded-fonts found")
sys.stdout.write(next(iter(dirs)))
' "$package" "$kind" "$has_dep" "${root:-}" <<< "$full_meta") || return 1
        dir=${dir%$'\r'}
    fi
    if [[ -n $dir ]]; then
        if [[ $dir != /* && $dir != [A-Za-z]:/* && -n ${root:-} && -d "$root/$dir" ]]; then
            dir="$root/$dir"
        fi
        for face in "${faces[@]}"; do
            if [[ ! -f "$dir/$face" ]]; then
                echo "missing Rune full Inter face: $dir/$face" >&2
                return 1
            fi
            cp "$dir/$face" "$dest/" || return 1
        done
    fi
}

# `rune-kit-core`'s optional `math` feature omits its deflated RaTeX wasm module and KaTeX font
# pack from `app_bg.wasm` on browser `wasm32` and fetches them lazily from `math/` beside the
# page. Locate them via the build's dep-info (`src/math/web_worker.rs` is compiled iff `math` is
# enabled for `wasm32-unknown-unknown`) or via `cargo metadata` for git/registry dependencies.
copy_math_assets() {
    local dep=$1 dest=$2 dir= has_dep=0 need_meta=1 full_meta= asset=
    local assets=(ratex-math.wasm.deflate katex-fonts.pack.deflate)
    if [[ -f $dep ]]; then
        has_dep=1
        dir=$(awk '
            {
                gsub(/\r$/, "")
                gsub(/\\ /, "\034")
                gsub(/\\/, "/")
                n = split($0, a, /[ \t]+/)
                for (i = 1; i <= n; i++) {
                    gsub(/\034/, " ", a[i])
                    sub(/:$/, "", a[i])
                    if (a[i] ~ /(^|\/)assets\/math\/ratex-math\.wasm\.deflate$/) {
                        sub(/\/ratex-math\.wasm\.deflate$/, "", a[i])
                        print a[i]
                        exit
                    }
                    if (a[i] ~ /(^|\/)src\/math\/web_worker\.rs$/) {
                        if (a[i] == "src/math/web_worker.rs") {
                            print "assets/math"
                        } else {
                            sub(/\/src\/math\/web_worker\.rs$/, "/assets/math", a[i])
                            print a[i]
                        }
                        exit
                    }
                }
            }
        ' "$dep") || return 1
        dir=${dir%$'\r'}
    fi
    if [[ -z $dir && $has_dep == 1 && -f "${root:-}/Cargo.lock" ]]; then
        need_meta=$(py_lf -c '
import sys, tomllib
pkgs = tomllib.load(open(sys.argv[1], "rb")).get("package", [])
print("1" if any(p.get("name") == "rune-kit-core" and p.get("source") for p in pkgs) else "0")
' "$root/Cargo.lock") || return 1
        need_meta=${need_meta%$'\r'}
    fi
    if [[ -z $dir && $need_meta == 1 ]]; then
        if ! full_meta=$("$cargo" metadata --format-version 1 --offline --filter-platform wasm32-unknown-unknown 2>/dev/null); then
            if ! full_meta=$("$cargo" metadata --format-version 1 --filter-platform wasm32-unknown-unknown); then
                echo "failed to locate Rune math assets: cargo metadata failed" >&2
                return 1
            fi
        fi
        dir=$(py_lf -c '
import json, sys
m = json.load(sys.stdin)
pkg_name, kind, has_dep = sys.argv[1], sys.argv[2], sys.argv[3] == "1"
pkgs = {p["id"]: p for p in m["packages"]}
members = set(m.get("workspace_members", []))
root = next((p["id"] for p in m["packages"] if p["id"] in members and p["name"] == pkg_name), None)
if root is None:
    root = next((p["id"] for p in m["packages"] if p["name"] == pkg_name), None)
if root is None:
    sys.exit(f"failed to locate Rune math assets: package {pkg_name!r} not in cargo metadata")
resolve = m.get("resolve") or {}
nodes = {n["id"]: n for n in resolve.get("nodes", [])}
if root not in nodes:
    sys.exit(f"failed to locate Rune math assets: package {pkg_name!r} missing from resolve graph")
seen, todo, kits = {root}, [root], []
while todo:
    cur = todo.pop()
    node = nodes.get(cur)
    if node is None:
        continue
    if pkgs[cur]["name"] == "rune-kit-core":
        kits.append((pkgs[cur], node))
    allow_dev = cur == root and kind == "example"
    for dep in node.get("deps", []):
        kinds = dep.get("dep_kinds") or [{"kind": None}]
        if not any(dk.get("kind") is None or (allow_dev and dk.get("kind") == "dev") for dk in kinds):
            continue
        pid = dep["pkg"]
        if pid not in seen and pid in pkgs:
            seen.add(pid)
            todo.append(pid)
with_math = [p for p, n in kits if "math" in n.get("features", []) and not (has_dep and p.get("source") is None)]
if not with_math:
    sys.exit(0)
dirs = set()
for p in with_math:
    parts = p["manifest_path"].replace("\\", "/").rsplit("/", 1)
    dirs.add((parts[0] + "/assets/math") if len(parts) == 2 else "assets/math")
if len(dirs) != 1:
    sys.exit("failed to locate Rune math assets: multiple rune-kit-core packages with math found")
sys.stdout.write(next(iter(dirs)))
' "$package" "$kind" "$has_dep" <<< "$full_meta") || return 1
        dir=${dir%$'\r'}
    fi
    if [[ -n $dir ]]; then
        if [[ $dir != /* && $dir != [A-Za-z]:/* && -n ${root:-} && -d "$root/$dir" ]]; then
            dir="$root/$dir"
        fi
        mkdir -p "$dest/math" || return 1
        for asset in "${assets[@]}"; do
            if [[ ! -f "$dir/$asset" ]]; then
                echo "missing Rune math asset: $dir/$asset" >&2
                return 1
            fi
            cp "$dir/$asset" "$dest/math/" || return 1
        done
    fi
}

# `rune-highlights` executes `vendor/highlights.wasm` natively via browser `WebAssembly` on
# `wasm32-unknown-unknown` and fetches `highlights.wasm` beside `app.js` on the first syntax
# highlight request. Locate it via the build's dep-info (`src/wasm_host.rs` is compiled iff
# `rune-highlights` is linked for `wasm32-unknown-unknown`) or via `cargo metadata` for
# git/registry dependencies.
copy_highlights_wasm() {
    local dep=$1 dest=$2 dir= has_dep=0 need_meta=1 full_meta=
    if [[ -f $dep ]]; then
        has_dep=1
        dir=$(awk '
            {
                gsub(/\r$/, "")
                gsub(/\\ /, "\034")
                gsub(/\\/, "/")
                n = split($0, a, /[ \t]+/)
                for (i = 1; i <= n; i++) {
                    gsub(/\034/, " ", a[i])
                    sub(/:$/, "", a[i])
                    if (a[i] ~ /(^|\/)rune-highlights\/vendor\/highlights\.wasm$/ || a[i] == "vendor/highlights.wasm") {
                        sub(/\/highlights\.wasm$/, "", a[i])
                        print a[i]
                        exit
                    }
                    if (a[i] ~ /(^|\/)rune-highlights\/src\/wasm_host\.rs$/ || a[i] == "src/wasm_host.rs") {
                        if (a[i] == "src/wasm_host.rs") {
                            print "vendor"
                        } else {
                            sub(/\/src\/wasm_host\.rs$/, "/vendor", a[i])
                            print a[i]
                        }
                        exit
                    }
                }
            }
        ' "$dep") || return 1
        dir=${dir%$'\r'}
    fi
    if [[ -z $dir && $has_dep == 1 && -f "${root:-}/Cargo.lock" ]]; then
        need_meta=$(py_lf -c '
import sys, tomllib
pkgs = tomllib.load(open(sys.argv[1], "rb")).get("package", [])
print("1" if any(p.get("name") == "rune-highlights" and p.get("source") for p in pkgs) else "0")
' "$root/Cargo.lock") || return 1
        need_meta=${need_meta%$'\r'}
    fi
    if [[ -z $dir && $need_meta == 1 ]]; then
        if ! full_meta=$("$cargo" metadata --format-version 1 --offline --filter-platform wasm32-unknown-unknown 2>/dev/null); then
            if ! full_meta=$("$cargo" metadata --format-version 1 --filter-platform wasm32-unknown-unknown); then
                echo "failed to locate Rune highlights.wasm: cargo metadata failed" >&2
                return 1
            fi
        fi
        dir=$(py_lf -c '
import json, sys
m = json.load(sys.stdin)
pkg_name, kind, has_dep = sys.argv[1], sys.argv[2], sys.argv[3] == "1"
pkgs = {p["id"]: p for p in m["packages"]}
members = set(m.get("workspace_members", []))
root = next((p["id"] for p in m["packages"] if p["id"] in members and p["name"] == pkg_name), None)
if root is None:
    root = next((p["id"] for p in m["packages"] if p["name"] == pkg_name), None)
if root is None:
    sys.exit(f"failed to locate Rune highlights.wasm: package {pkg_name!r} not in cargo metadata")
resolve = m.get("resolve") or {}
nodes = {n["id"]: n for n in resolve.get("nodes", [])}
if root not in nodes:
    sys.exit(f"failed to locate Rune highlights.wasm: package {pkg_name!r} missing from resolve graph")
seen, todo, hls = {root}, [root], []
while todo:
    cur = todo.pop()
    node = nodes.get(cur)
    if node is None:
        continue
    if pkgs[cur]["name"] == "rune-highlights":
        hls.append(pkgs[cur])
    allow_dev = cur == root and kind == "example"
    for dep in node.get("deps", []):
        kinds = dep.get("dep_kinds") or [{"kind": None}]
        if not any(dk.get("kind") is None or (allow_dev and dk.get("kind") == "dev") for dk in kinds):
            continue
        pid = dep["pkg"]
        if pid not in seen and pid in pkgs:
            seen.add(pid)
            todo.append(pid)
found = [p for p in hls if not (has_dep and p.get("source") is None)]
if not found:
    sys.exit(0)
dirs = set()
for p in found:
    parts = p["manifest_path"].replace("\\", "/").rsplit("/", 1)
    dirs.add((parts[0] + "/vendor") if len(parts) == 2 else "vendor")
if len(dirs) != 1:
    sys.exit("failed to locate Rune highlights.wasm: multiple rune-highlights packages found")
sys.stdout.write(next(iter(dirs)))
' "$package" "$kind" "$has_dep" <<< "$full_meta") || return 1
        dir=${dir%$'\r'}
    fi
    if [[ -n $dir ]]; then
        if [[ $dir != /* && $dir != [A-Za-z]:/* && -n ${root:-} && -d "$root/$dir" ]]; then
            dir="$root/$dir"
        fi
        if [[ ! -f "$dir/highlights.wasm" ]]; then
            echo "missing Rune highlights module: $dir/highlights.wasm" >&2
            return 1
        fi
        cp "$dir/highlights.wasm" "$dest/highlights.wasm" || return 1
    fi
}

strip_wasm_name_section() {
    local src=$1 dst=$2 helper="$script_dir/wasm-size-report.mjs" py_helper="$script_dir/wasm-size-report.py"
    if [[ -f $helper ]] && command -v node >/dev/null 2>&1; then
        node "$helper" --strip-name "$src" "$dst"
    elif [[ -f $helper ]] && command -v bun >/dev/null 2>&1; then
        bun "$helper" --strip-name "$src" "$dst"
    else
        python3 "$py_helper" --strip-name "$src" "$dst"
    fi
}

run_wasm_size_helper() {
    local helper="$script_dir/wasm-size-report.mjs" py_helper="$script_dir/wasm-size-report.py"
    local out_val
    if [[ -f $helper ]] && command -v node >/dev/null 2>&1; then
        out_val=$(node "$helper" "$@") || return 1
    elif [[ -f $helper ]] && command -v bun >/dev/null 2>&1; then
        out_val=$(bun "$helper" "$@") || return 1
    else
        out_val=$(py_lf "$py_helper" "$@") || return 1
    fi
    printf '%s\n' "${out_val%$'\r'}"
}

measure_wasm_brotli() {
    local file=$1 strip_names=${2:-false}
    local args=(--brotli-size)
    $strip_names && args+=(--strip)
    args+=("$file")
    run_wasm_size_helper "${args[@]}"
}

measure_wasm_transfer() {
    local file=$1 strip_names=${2:-false} forced_metric=${3:-}
    local args=(--transfer-size)
    $strip_names && args+=(--strip)
    [[ -n $forced_metric ]] && args+=(--metric "$forced_metric")
    args+=("$file")
    run_wasm_size_helper "${args[@]}"
}

measure_wasm_raw() {
    local file=$1 strip_names=${2:-false}
    local args=(--raw-size)
    $strip_names && args+=(--strip)
    args+=("$file")
    run_wasm_size_helper "${args[@]}"
}

# Optimizes a single .wasm file in place according to --opt-by brotli|raw, --opt-level z|s|3|none,
# or the default transfer-size-guarded --opt/--size 1x -Oz pass.
optimize_wasm_file() {
    local wasm_path=$1 keep_names=$2 strip_for_measure=$3 run_opt=${4:-true}
    local keep=()
    $keep_names && keep=(-g)
    local wasm_opt_features=(--enable-bulk-memory --enable-nontrapping-float-to-int --enable-sign-ext --enable-reference-types)
    if [[ $opt_by == brotli ]]; then
        local best_lvl=none best_file="$wasm_path" best_br best_raw
        best_br=$(measure_wasm_brotli "$wasm_path" "$strip_for_measure") || return 1
        best_br=${best_br%$'\r'}
        [[ ${best_br:-} =~ ^[0-9]+$ ]] || return 1
        if $strip_for_measure; then
            best_raw=$(measure_wasm_raw "$wasm_path" true) || return 1
            best_raw=${best_raw%$'\r'}
        else
            best_raw=$(wc -c < "$wasm_path" | tr -d '[:space:]')
        fi
        [[ ${best_raw:-} =~ ^[0-9]+$ ]] || return 1
        local lvl cand cand_br cand_raw
        for lvl in z s 3; do
            cand="${wasm_path}.trial-${lvl}.wasm"
            wasm-opt "-O${lvl}" ${keep[@]+"${keep[@]}"} "${wasm_opt_features[@]}" \
                "$wasm_path" -o "$cand" || { rm -f "${wasm_path}".trial-*.wasm; return 1; }
            cand_br=$(measure_wasm_brotli "$cand" "$strip_for_measure") || { rm -f "${wasm_path}".trial-*.wasm; return 1; }
            cand_br=${cand_br%$'\r'}
            [[ ${cand_br:-} =~ ^[0-9]+$ ]] || { rm -f "${wasm_path}".trial-*.wasm; return 1; }
            if $strip_for_measure; then
                cand_raw=$(measure_wasm_raw "$cand" true) || { rm -f "${wasm_path}".trial-*.wasm; return 1; }
                cand_raw=${cand_raw%$'\r'}
            else
                cand_raw=$(wc -c < "$cand" | tr -d '[:space:]')
            fi
            [[ ${cand_raw:-} =~ ^[0-9]+$ ]] || { rm -f "${wasm_path}".trial-*.wasm; return 1; }
            if (( cand_br < best_br || (cand_br == best_br && cand_raw < best_raw) )); then
                best_lvl=$lvl
                best_file=$cand
                best_br=$cand_br
                best_raw=$cand_raw
            fi
        done
        if [[ $best_lvl != none ]]; then
            mv "$best_file" "$wasm_path" || { rm -f "${wasm_path}".trial-*.wasm; return 1; }
        fi
        rm -f "${wasm_path}".trial-*.wasm || return 1
        local best_label="none"
        [[ $best_lvl != none ]] && best_label="-O${best_lvl}"
        echo "opt-by brotli: $(basename "$wasm_path") -> $best_label ($best_br bytes brotli)" >&2
        return 0
    fi
    if [[ $opt_by == raw ]]; then
        local orig_raw cand_raw cand="${wasm_path}.opt.wasm" best_label="none" best_raw
        orig_raw=$(measure_wasm_raw "$wasm_path" "$strip_for_measure") || return 1
        orig_raw=${orig_raw%$'\r'}
        [[ ${orig_raw:-} =~ ^[0-9]+$ ]] || return 1
        best_raw=$orig_raw
        wasm-opt -Oz ${keep[@]+"${keep[@]}"} "${wasm_opt_features[@]}" \
            "$wasm_path" -o "$cand" || { rm -f "$cand"; return 1; }
        cand_raw=$(measure_wasm_raw "$cand" "$strip_for_measure") || { rm -f "$cand"; return 1; }
        cand_raw=${cand_raw%$'\r'}
        [[ ${cand_raw:-} =~ ^[0-9]+$ ]] || { rm -f "$cand"; return 1; }
        if (( cand_raw < orig_raw )); then
            mv "$cand" "$wasm_path" || { rm -f "$cand"; return 1; }
            best_label="-Oz"
            best_raw=$cand_raw
        else
            rm -f "$cand" || return 1
        fi
        echo "opt-by raw: $(basename "$wasm_path") -> $best_label ($best_raw bytes raw)" >&2
        return 0
    fi
    if $opt_level_explicit; then
        [[ $opt_level == none ]] && return 0
        if ! wasm-opt "-O${opt_level}" ${keep[@]+"${keep[@]}"} "${wasm_opt_features[@]}" \
            "$wasm_path" -o "${wasm_path}.opt.wasm"; then
            rm -f "${wasm_path}.opt.wasm"
            return 1
        fi
        mv "${wasm_path}.opt.wasm" "$wasm_path" || { rm -f "${wasm_path}.opt.wasm"; return 1; }
        return 0
    fi
    if $run_opt; then
        local cand="${wasm_path}.opt.wasm" out_val metric orig_comp orig_raw cand_metric cand_comp cand_raw
        out_val=$(measure_wasm_transfer "$wasm_path" "$strip_for_measure") || return 1
        out_val=${out_val%$'\r'}
        read -r metric orig_comp orig_raw <<< "$out_val"
        [[ -n ${metric:-} && ${orig_comp:-} =~ ^[0-9]+$ && ${orig_raw:-} =~ ^[0-9]+$ ]] || return 1
        wasm-opt -Oz ${keep[@]+"${keep[@]}"} "${wasm_opt_features[@]}" \
            "$wasm_path" -o "$cand" || { rm -f "$cand"; return 1; }
        out_val=$(measure_wasm_transfer "$cand" "$strip_for_measure" "$metric") || { rm -f "$cand"; return 1; }
        out_val=${out_val%$'\r'}
        read -r cand_metric cand_comp cand_raw <<< "$out_val"
        [[ ${cand_metric:-} == "$metric" && ${cand_comp:-} =~ ^[0-9]+$ && ${cand_raw:-} =~ ^[0-9]+$ ]] || { rm -f "$cand"; return 1; }
        if (( cand_comp < orig_comp || (cand_comp == orig_comp && cand_raw < orig_raw) )); then
            mv "$cand" "$wasm_path" || { rm -f "$cand"; return 1; }
        else
            rm -f "$cand" || return 1
            if (( cand_comp > orig_comp )); then
                echo "note: $(basename "$wasm_path"): keeping unoptimized wasm (wasm-opt -Oz grew $metric size from $orig_comp to $cand_comp bytes; pass --opt-by raw to prefer smaller raw bytes, or --opt-level z to force -Oz)" >&2
            elif (( cand_raw > orig_raw )); then
                echo "note: $(basename "$wasm_path"): keeping unoptimized wasm (wasm-opt -Oz kept $metric size at $orig_comp bytes but grew raw size from $orig_raw to $cand_raw bytes; pass --opt-level z to force -Oz)" >&2
            fi
        fi
    fi
}

# Minifies wasm-bindgen's emitted JS entry module and standalone ESM snippets per file
# (without bundling) so `./snippets/<hash>/` imports stay intact. Runs before
# `content_address_snippets` so snippet directory hashes reflect the minified bytes.
# Symlinks are skipped here so `content_address_snippets` rejects them fail-closed.
minify_bindgen_js() {
    local bindgen_dir=$1 out_name=$2
    local -a files=()
    local entry="$bindgen_dir/${out_name}.js"
    if [[ -f $entry && ! -L $entry ]]; then
        files+=("$entry")
    fi
    if [[ -d "$bindgen_dir/snippets" && ! -L "$bindgen_dir/snippets" ]]; then
        local snip_file
        while IFS= read -r -d '' snip_file; do
            files+=("$snip_file")
        done < <(find "$bindgen_dir/snippets" -type f \( -name '*.js' -o -name '*.mjs' \) -print0)
    fi
    local f tmp
    for f in ${files[@]+"${files[@]}"}; do
        tmp="$(mktemp "$(dirname -- "$f")/.rune-min-XXXXXX")" || return 1
        esbuild "$f" --minify --outfile="$tmp" || { rm -f "$tmp"; return 1; }
        mv -f "$tmp" "$f" || { rm -f "$tmp"; return 1; }
    done
}

run_rune_split() {
    if [[ -n ${RUNE_CLI:-} ]]; then
        "$RUNE_CLI" split "$@" >&2
    elif [[ ${has_rune_cli_member:-false} == true ]]; then
        "$cargo" run -p rune-cli -- split "$@" >&2
    elif command -v rune >/dev/null 2>&1; then
        rune split "$@" >&2
    else
        "$cargo" run -p rune-cli -- split "$@" >&2
    fi
}

run_rune_strip_panics() {
    local -a extra=()
    $strip_debug_fmt && extra+=(--strip-debug-fmt)
    if [[ -n ${RUNE_CLI:-} ]]; then
        "$RUNE_CLI" strip-panics ${extra[@]+"${extra[@]}"} "$@" >&2
    elif [[ ${has_rune_cli_member:-false} == true ]]; then
        "$cargo" run -p rune-cli -- strip-panics ${extra[@]+"${extra[@]}"} "$@" >&2
    elif command -v rune >/dev/null 2>&1; then
        rune strip-panics ${extra[@]+"${extra[@]}"} "$@" >&2
    else
        "$cargo" run -p rune-cli -- strip-panics ${extra[@]+"${extra[@]}"} "$@" >&2
    fi
}

# Drops dead function stubs, imports, and unused module elements left behind by `rune strip-panics`
# whenever binaryen's `wasm-opt` is available on PATH (even if `-Oz` is skipped or rejected).
run_wasm_opt_dce() {
    local wasm_path=$1 keep_names=$2
    command -v wasm-opt >/dev/null 2>&1 || return 0
    local -a keep=()
    $keep_names && keep=(-g)
    local wasm_opt_features=(--enable-bulk-memory --enable-nontrapping-float-to-int --enable-sign-ext --enable-reference-types)
    local tmp="${wasm_path}.dce.wasm"
    if wasm-opt --dce --vacuum --remove-unused-module-elements --remove-unused-names \
        ${keep[@]+"${keep[@]}"} "${wasm_opt_features[@]}" "$wasm_path" -o "$tmp" >/dev/null 2>&1; then
        mv -f "$tmp" "$wasm_path" || { rm -f "$tmp"; return 1; }
    else
        rm -f "$tmp"
    fi
}

run_size_report() {
    local shipped=$1 named=$2 fmt=$3 manifest_path=${4:-} webgl_wasm=${5:-} webgl_manifest=${6:-}
    local helper="$script_dir/wasm-size-report.mjs" py_helper="$script_dir/wasm-size-report.py"
    local args=(--wasm "$shipped" --named "$named")
    if [[ -n $manifest_path && -f $manifest_path ]]; then
        args+=(--manifest "$manifest_path")
    else
        args+=(--no-manifest)
    fi
    if [[ -n $webgl_wasm && -f $webgl_wasm ]]; then
        args+=(--webgl-wasm "$webgl_wasm")
        if [[ -n $webgl_manifest && -f $webgl_manifest ]]; then
            args+=(--webgl-manifest "$webgl_manifest")
        fi
    fi
    [[ $fmt == json ]] && args+=(--json)
    if [[ -f $helper ]] && command -v node >/dev/null 2>&1; then
        node "$helper" "${args[@]}"
    elif [[ -f $helper ]] && command -v bun >/dev/null 2>&1; then
        bun "$helper" "${args[@]}"
    else
        py_lf "$py_helper" "${args[@]}"
    fi
}

# Resolve which Cargo feature enables WebGL2 for `--dual-gpu`: an explicit `--webgl-feature`
# wins, then a `webgl` feature declared on the app crate itself, otherwise `rune/webgl`.
resolve_webgl_feature() {
    if [[ -n $webgl_feature ]]; then
        printf '%s\n' "$webgl_feature"
        return 0
    fi
    local resolved
    resolved=$(py_lf -c '
import json, sys
m = json.load(sys.stdin)
p = next((p for p in m["packages"] if p["name"] == sys.argv[1]), None)
if p is not None and "webgl" in (p.get("features") or {}):
    print("webgl")
else:
    print("rune/webgl")
' "$package" <<< "$meta") || return 1
    printf '%s\n' "${resolved%$'\r'}"
}

validate_dual_gpu_features() {
    local gl_feat=$1
    shift
    local expect_val=false arg= tok=
    local -a toks=()
    for arg in "$@"; do
        if $expect_val; then
            expect_val=false
            toks=()
            IFS=$', \t\r' read -r -a toks <<< "${arg//$'\n'/ }"
            for tok in ${toks[@]+"${toks[@]}"}; do
                if [[ $tok == "$gl_feat" || $tok == "webgl" || $tok == "rune/webgl" ]]; then
                    echo "--dual-gpu already builds the WebGL2 variant with '$gl_feat'; omit '$tok' from --features so the WebGPU variant stays slim" >&2
                    return 2
                fi
            done
        elif [[ $arg == "--features" ]]; then
            expect_val=true
        fi
    done
}

# Post-processes wasm-bindgen's generated `--target web` ES module so host pages restarting a
# panicked or torn-down instance in place can drop the old module's references (`wasm`,
# `wasmInstance`, `wasmModule`, and cached linear-memory typed-array views) via `releaseInstance()`
# and turn `FinalizationRegistry` callbacks (`CLOSURE_DTORS` and wrapper finalizers) into no-ops
# once `wasm` is cleared. On `--split` builds, also wires `globalThis.__runeSplitBindMain(wasm, module)`
# inside `__wbg_finalize_init` before `wasm.__wbindgen_start()` so profile-split cold functions
# reached during `start` can load their chunks synchronously instead of trapping on an empty
# loader slot.
patch_wasm_bindgen_release() {
    local js_path=$1 dts_path=$2 bg_dts_path=${3:-} pre_split_wasm=${4:-} main_split_wasm=${5:-}
    [[ -f $js_path ]] || return 0
    python3 - "$js_path" "$dts_path" "$bg_dts_path" "$pre_split_wasm" "$main_split_wasm" <<'PY'
import pathlib, re, sys

js_path = pathlib.Path(sys.argv[1])
dts_path = pathlib.Path(sys.argv[2]) if len(sys.argv) > 2 and sys.argv[2] else None
bg_dts_path = pathlib.Path(sys.argv[3]) if len(sys.argv) > 3 and sys.argv[3] else None
pre_split_wasm = pathlib.Path(sys.argv[4]) if len(sys.argv) > 4 and sys.argv[4] else None
main_split_wasm = pathlib.Path(sys.argv[5]) if len(sys.argv) > 5 and sys.argv[5] else None
strip_split = pre_split_wasm is not None or main_split_wasm is not None
src = js_path.read_text(encoding="utf-8")

KEEP_EXPORTS = frozenset({"memory", "default", "InitOutput", "releaseInstance"})
INTERNAL_SPLIT_PREFIXES = (
    "__rune_main_",
    "__rune_shared_",
    "__rune_host_",
    "__rune_gen_",
    "__rune_split_guard_",
)
INTERNAL_RUNTIME_EXPORTS = frozenset({"__indirect_function_table", "__stack_pointer", "__rune_split_loader_slot"})
INIT_OUTPUT_START_RE = re.compile(r"^\s*export\s+interface\s+InitOutput\s*\{")
READONLY_DECL_RE = re.compile(
    r"^\s*readonly\s+(?:'([^']*)'|\"([^\"]*)\"|([^\s?:]+))\s*[?:]"
)
EXPORT_DECL_RE = re.compile(
    r"^\s*export\s+(?:declare\s+)?(?:function|const|let|var)\s+([A-Za-z_$][\w$]*)\s*[(:<]"
)


def read_u32(buf: bytes, pos: int, end: int):
    val = 0
    shift = 0
    for i in range(5):
        if pos >= end:
            return None, end
        byte = buf[pos]
        pos += 1
        if i == 4 and (byte & 0xF0):
            return None, end
        val |= (byte & 0x7F) << shift
        if not (byte & 0x80):
            return val, pos
        shift += 7
    return None, end


VALID_EXPORT_KINDS = frozenset((0, 1, 2, 3, 4))


def read_wasm_exports(path):
    if path is None or not path.is_file():
        return None
    data = path.read_bytes()
    if len(data) < 8 or data[:8] != b"\x00asm\x01\x00\x00\x00":
        return None
    exports = None
    pos = 8
    n = len(data)
    while pos < n:
        sec_id = data[pos]
        pos += 1
        sec_size, pos = read_u32(data, pos, n)
        if sec_size is None:
            return None
        sec_end = pos + sec_size
        if sec_end > n:
            return None
        if sec_id == 7:
            if exports is not None:
                return None
            exports = set()
            count, p = read_u32(data, pos, sec_end)
            if count is None:
                return None
            for _ in range(count):
                name_len, p = read_u32(data, p, sec_end)
                if name_len is None or p + name_len >= sec_end:
                    return None
                try:
                    name = data[p : p + name_len].decode("utf-8", errors="strict")
                except UnicodeDecodeError:
                    return None
                p += name_len
                if data[p] not in VALID_EXPORT_KINDS:
                    return None
                p += 1
                idx, p = read_u32(data, p, sec_end)
                if idx is None:
                    return None
                exports.add(name)
            if p != sec_end:
                return None
        pos = sec_end
    return exports if exports is not None else set()


def is_internal_split_name(name: str, bridge_names: set) -> bool:
    if name in KEEP_EXPORTS:
        return False
    return (
        name in bridge_names
        or name in INTERNAL_RUNTIME_EXPORTS
        or name.startswith(INTERNAL_SPLIT_PREFIXES)
    )


def scan_dts_braces(line: str, in_block_comment: bool):
    delta = 0
    quote = None
    escaped = False
    i = 0
    n = len(line)
    while i < n:
        ch = line[i]
        if in_block_comment:
            if ch == "*" and i + 1 < n and line[i + 1] == "/":
                in_block_comment = False
                i += 2
                continue
        elif quote is not None:
            if escaped:
                escaped = False
            elif ch == "\\":
                escaped = True
            elif ch == quote:
                quote = None
        else:
            if ch == "/" and i + 1 < n and line[i + 1] == "/":
                break
            if ch == "/" and i + 1 < n and line[i + 1] == "*":
                in_block_comment = True
                i += 2
                continue
            if ch in ("'", '"', "`"):
                quote = ch
            elif ch == "{":
                delta += 1
            elif ch == "}":
                delta -= 1
        i += 1
    return delta, in_block_comment


def strip_internal_split_dts(text: str, bridge_names: set) -> str:
    out = []
    init_depth = 0
    in_block_comment = False
    for line in text.splitlines(keepends=True):
        was_in_block = in_block_comment
        delta, in_block_comment = scan_dts_braces(line, in_block_comment)
        if init_depth == 0:
            if not was_in_block and INIT_OUTPUT_START_RE.match(line):
                init_depth = max(0, delta)
                out.append(line)
                continue
            if not was_in_block:
                m = EXPORT_DECL_RE.match(line)
                if m and is_internal_split_name(m.group(1), bridge_names):
                    continue
            out.append(line)
            continue
        prev_depth = init_depth
        init_depth = max(0, init_depth + delta)
        if not was_in_block and prev_depth == 1:
            m = READONLY_DECL_RE.match(line)
            if m:
                name = next(g for g in m.groups() if g is not None)
                if is_internal_split_name(name, bridge_names):
                    continue
        out.append(line)
    return "".join(out)

RELEASE_VAR_RE = re.compile(
    r"^(?:wasm(?:Instance|Module)?|__wbg_init_memory|cached[A-Za-z0-9_]*Memory[0-9]*)$"
)


def guard_finalization_registries(code: str) -> str:
    marker = re.compile(r"new\s+FinalizationRegistry\s*\(")
    out = []
    pos = 0
    for m in marker.finditer(code):
        depth = 1
        i = m.end()
        quote = None
        escaped = False
        while i < len(code) and depth > 0:
            ch = code[i]
            if quote is not None:
                if escaped:
                    escaped = False
                elif ch == "\\":
                    escaped = True
                elif ch == quote:
                    quote = None
            else:
                if ch in ("'", '"', "`"):
                    quote = ch
                elif ch == "(":
                    depth += 1
                elif ch == ")":
                    depth -= 1
            i += 1
        if depth != 0:
            continue
        inner = code[m.end() : i - 1]
        if "typeof wasm === 'undefined'" in inner:
            continue
        arrow = re.match(
            r"^(\s*(?:\([^)]*\)|[A-Za-z_$][\w$]*)\s*=>\s*)([\s\S]*)$",
            inner,
        )
        func = re.match(
            r"^(\s*function(?:\s+[A-Za-z_$][\w$]*)?\s*\([^)]*\)\s*\{)([\s\S]*)$",
            inner,
        )
        rewritten = None
        if arrow:
            head, body = arrow.group(1), arrow.group(2)
            if body.startswith("{"):
                rewritten = f"{head}{{ if (typeof wasm === 'undefined') return;{body[1:]}"
            else:
                rewritten = f"{head}{{ if (typeof wasm === 'undefined') return; return ({body.strip()}); }}"
        elif func:
            rewritten = f"{func.group(1)} if (typeof wasm === 'undefined') return;{func.group(2)}"
        if rewritten is not None:
            out.append(code[pos : m.end()])
            out.append(rewritten)
            out.append(")")
            pos = i
    out.append(code[pos:])
    return "".join(out)


def split_top_level_commas(decl_body: str) -> list[str]:
    parts = []
    start = 0
    depth = 0
    quote = None
    escaped = False
    for idx, ch in enumerate(decl_body):
        if quote is not None:
            if escaped:
                escaped = False
            elif ch == "\\":
                escaped = True
            elif ch == quote:
                quote = None
        else:
            if ch in ("'", '"', "`"):
                quote = ch
            elif ch in "([{":
                depth += 1
            elif ch in ")]}":
                depth = max(0, depth - 1)
            elif ch == "," and depth == 0:
                parts.append(decl_body[start:idx])
                start = idx + 1
    parts.append(decl_body[start:])
    return parts


def discover_release_bindings(code: str) -> list[str]:
    declared = []
    seen = set()
    for match in re.finditer(r"(?m)^(?:let|var)\s+([^;]+);", code):
        for item in split_top_level_commas(match.group(1)):
            ident_match = re.match(r"^\s*([A-Za-z_$][\w$]*)", item)
            if not ident_match:
                continue
            name = ident_match.group(1)
            if RELEASE_VAR_RE.match(name) and name not in seen:
                seen.add(name)
                declared.append(name)
    return declared


FINALIZE_INIT_RE = re.compile(
    r"\bfunction\s+__wbg_finalize_init\s*\(([^)]*)\)\s*\{"
)


def strip_js_comments_and_strings(line: str, in_block_comment: bool):
    out = []
    delta = 0
    quote = None
    escaped = False
    i = 0
    n = len(line)
    while i < n:
        ch = line[i]
        if in_block_comment:
            if ch == "*" and i + 1 < n and line[i + 1] == "/":
                in_block_comment = False
                out.append("  ")
                i += 2
                continue
            out.append(" ")
        elif quote is not None:
            if escaped:
                escaped = False
            elif ch == "\\":
                escaped = True
            elif ch == quote:
                quote = None
            out.append(" ")
        else:
            if ch == "/" and i + 1 < n and line[i + 1] == "/":
                break
            if ch == "/" and i + 1 < n and line[i + 1] == "*":
                in_block_comment = True
                out.append("  ")
                i += 2
                continue
            if ch in ("'", '"', "`"):
                quote = ch
                out.append(" ")
            else:
                if ch == "{":
                    delta += 1
                elif ch == "}":
                    delta -= 1
                out.append(ch)
        i += 1
    return "".join(out), delta, in_block_comment


def find_matching_brace(code: str, open_idx: int) -> int:
    depth = 1
    i = open_idx + 1
    n = len(code)
    quote = None
    escaped = False
    in_line_comment = False
    in_block_comment = False
    while i < n and depth > 0:
        ch = code[i]
        if in_line_comment:
            if ch == "\n":
                in_line_comment = False
        elif in_block_comment:
            if ch == "*" and i + 1 < n and code[i + 1] == "/":
                in_block_comment = False
                i += 2
                continue
        elif quote is not None:
            if escaped:
                escaped = False
            elif ch == "\\":
                escaped = True
            elif ch == quote:
                quote = None
        else:
            if ch == "/" and i + 1 < n and code[i + 1] == "/":
                in_line_comment = True
                i += 2
                continue
            if ch == "/" and i + 1 < n and code[i + 1] == "*":
                in_block_comment = True
                i += 2
                continue
            if ch in ("'", '"', "`"):
                quote = ch
            elif ch == "{":
                depth += 1
            elif ch == "}":
                depth -= 1
        i += 1
    return i - 1 if depth == 0 else -1


def build_split_bind_hook(wasm_var: str, mod_arg: str, indent: str, inline: bool) -> str:
    resolve_expr = (
        "(typeof globalThis.window === 'object' && globalThis.window !== null "
        "&& typeof globalThis.window.__runeSplitBindMain === 'function' "
        "? globalThis.window.__runeSplitBindMain : undefined) "
        "?? globalThis.__runeSplitBindMain"
    )
    if inline:
        return (
            "{ const __runeBindMain = typeof globalThis !== 'undefined' "
            f"? ({resolve_expr}) : undefined; "
            f"if (typeof __runeBindMain === 'function') __runeBindMain({wasm_var}, {mod_arg}); }} "
        )
    return (
        f"{indent}if (typeof globalThis !== 'undefined') {{\n"
        f"{indent}    const __runeBindMain = {resolve_expr};\n"
        f"{indent}    if (typeof __runeBindMain === 'function') __runeBindMain({wasm_var}, {mod_arg});\n"
        f"{indent}}}\n"
    )


def inject_split_bind_before_start(code: str) -> str:
    if "__runeSplitBindMain" in code:
        return code

    m = FINALIZE_INIT_RE.search(code)
    if m is not None:
        open_idx = m.end() - 1
        close_idx = find_matching_brace(code, open_idx)
        if close_idx != -1:
            params = []
            for item in split_top_level_commas(m.group(1)):
                ident = re.match(r"^\s*([A-Za-z_$][\w$]*)", item)
                if ident:
                    params.append(ident.group(1))
            inst_param = params[0] if len(params) >= 1 else "instance"
            mod_arg = params[1] if len(params) >= 2 else "undefined"
            body = code[open_idx + 1 : close_idx]
            wasm_match = re.search(
                r"\b([A-Za-z_$][\w$]*)\s*=\s*" + re.escape(inst_param) + r"\.exports\b",
                body,
            )
            wasm_var = wasm_match.group(1) if wasm_match else "wasm"
            start_re = re.compile(
                r"\b" + re.escape(wasm_var) + r"(?:\?\.)?\.__wbindgen_start\s*(?:\?\.)?\("
            )
            return_re = re.compile(r"\breturn\s+" + re.escape(wasm_var) + r"\b")

            lines = body.splitlines(keepends=True)
            depth = 0
            in_block = False
            start_hit = None
            return_hit = None
            for idx, line in enumerate(lines):
                clean, delta, in_block = strip_js_comments_and_strings(line, in_block)
                if start_hit is None:
                    sm = start_re.search(clean)
                    if sm is not None:
                        start_hit = (idx, sm.start(), clean)
                if depth == 0 and return_hit is None:
                    rm = return_re.search(clean)
                    if rm is not None:
                        return_hit = (idx, rm.start(), clean)
                depth = max(0, depth + delta)

            hit = start_hit if start_hit is not None else return_hit
            if hit is not None:
                target_idx, col, clean = hit
                target_line = lines[target_idx]
                clean_prefix = clean[:col]
                last_sep = max(clean_prefix.rfind(";"), clean_prefix.rfind("{"))
                if last_sep != -1:
                    split_col = col if not clean_prefix[last_sep + 1 :].strip() else last_sep + 1
                    inline_hook = build_split_bind_hook(wasm_var, mod_arg, "", inline=True)
                    left = target_line[:split_col]
                    right = target_line[split_col:]
                    sep_space = " " if left and not left[-1].isspace() else ""
                    lines[target_idx] = left + sep_space + inline_hook + right
                else:
                    indent = target_line[: len(target_line) - len(target_line.lstrip(" \t"))]
                    lines.insert(
                        target_idx,
                        build_split_bind_hook(wasm_var, mod_arg, indent, inline=False),
                    )
                return code[: open_idx + 1] + "".join(lines) + code[close_idx:]

    fallback_re = re.compile(r"(?m)^([ \t]*)(wasm(?:\?\.)?\.__wbindgen_start\s*(?:\?\.)?\()")
    fm = fallback_re.search(code)
    if fm is not None:
        indent = fm.group(1)
        hook = build_split_bind_hook(
            "wasm",
            "typeof wasmModule !== 'undefined' ? wasmModule : undefined",
            indent,
            inline=False,
        )
        return code[: fm.start()] + hook + code[fm.start() :]
    return code


orig_src = src
if "export function releaseInstance(" not in src:
    src = guard_finalization_registries(src)

    resets = []
    for name in discover_release_bindings(src):
        value = "null" if name.startswith("cached") else "undefined"
        resets.append(f"    {name} = {value};")

    body = "\n".join(resets)
    snippet = (
        "\n// Drops module-scope WebAssembly instance and cached linear-memory view references so a\n"
        "// host page restarting in place can let the old instance be garbage collected.\n"
        "export function releaseInstance() {\n"
        + (body + "\n" if body else "")
        + "}\n"
    )
    if src and not src.endswith("\n"):
        src += "\n"
    src += snippet

if strip_split:
    src = inject_split_bind_before_start(src)

if src != orig_src:
    js_path.write_text(src, encoding="utf-8")

bridge_names = set()
if strip_split:
    pre_exports = read_wasm_exports(pre_split_wasm)
    main_exports = read_wasm_exports(main_split_wasm)
    if pre_exports is not None and main_exports is not None:
        bridge_names = (main_exports - pre_exports) - KEEP_EXPORTS

if dts_path is not None and dts_path.is_file():
    orig_dts = dts_path.read_text(encoding="utf-8")
    dts = strip_internal_split_dts(orig_dts, bridge_names) if strip_split else orig_dts
    if "export function releaseInstance(" not in dts:
        if dts and not dts.endswith("\n"):
            dts += "\n"
        dts += "export function releaseInstance(): void;\n"
    if dts != orig_dts:
        dts_path.write_text(dts, encoding="utf-8")

if strip_split and bg_dts_path is not None and bg_dts_path.is_file():
    orig_bg = bg_dts_path.read_text(encoding="utf-8")
    bg = strip_internal_split_dts(orig_bg, bridge_names)
    if bg != orig_bg:
        bg_dts_path.write_text(bg, encoding="utf-8")
PY
}

# Replaces wasm-bindgen's crate-disambiguator suffix on each `snippets/<crate>-<id>/` folder
# with the 16-hex SHA-256 of its file contents and rewrites `./snippets/<old>/` imports in the
# generated JS, `.d.ts`, and `_bg.wasm` Import Section (`section id == 2`). Keeps Vite-clean
# static relative paths (no `?v=` on snippets) while ensuring a CDN never serves a stale
# snippet when JS changes under the same crate hash and keeping wasm import descriptors in sync.
content_address_snippets() {
    local bindgen_dir=$1 out_name=$2
    python3 - "$bindgen_dir" "$out_name" <<'PY'
import hashlib
import os
import pathlib
import re
import shutil
import sys

WASM_MAGIC = b"\x00asm"
WASM_VERSION = b"\x01\x00\x00\x00"
SNIPPET_SPEC_RE = re.compile(
    r"'((?:\./)?snippets/)([^/'\r\n]+)/([^'\r\n]+)'"
    r'|"((?:\./)?snippets/)([^/"\r\n]+)/([^"\r\n]+)"'
)


def _unpack_snippet_match(match: re.Match[str]) -> tuple[str, str, str, str]:
    if match.group(1) is not None:
        return "'", match.group(1), match.group(2), match.group(3)
    return '"', match.group(4), match.group(5), match.group(6)


def hash_tree(root: pathlib.Path) -> str:
    h = hashlib.sha256()
    files = sorted(
        (p for p in root.rglob("*") if p.is_file()),
        key=lambda p: p.relative_to(root).as_posix(),
    )
    for p in files:
        rel = p.relative_to(root).as_posix()
        data = p.read_bytes()
        h.update(f"{len(rel)}:{rel}\0".encode("utf-8"))
        h.update(len(data).to_bytes(8, "little"))
        h.update(data)
    return h.hexdigest()[:16]


def encode_u32_leb128(value: int) -> bytes:
    if value < 0 or value > 0xFFFFFFFF:
        raise ValueError(f"wasm u32 value out of range: {value}")
    out = bytearray()
    while True:
        byte = value & 0x7F
        value >>= 7
        if value:
            out.append(byte | 0x80)
        else:
            out.append(byte)
            return bytes(out)


def read_u32_leb128(buf: bytes, pos: int, end: int) -> tuple[int, int]:
    result = 0
    shift = 0
    for _ in range(5):
        if pos >= end:
            raise ValueError("truncated wasm u32 LEB128")
        byte = buf[pos]
        pos += 1
        if shift == 28 and (byte & 0xF0) != 0:
            raise ValueError("wasm u32 LEB128 overflow")
        result |= (byte & 0x7F) << shift
        if (byte & 0x80) == 0:
            return result, pos
        shift += 7
    raise ValueError("wasm u32 LEB128 overflow")


def skip_u64_leb128(buf: bytes, pos: int, end: int) -> int:
    shift = 0
    for _ in range(10):
        if pos >= end:
            raise ValueError("truncated wasm u64 LEB128")
        byte = buf[pos]
        pos += 1
        if shift == 63 and (byte & 0xFE) != 0:
            raise ValueError("wasm u64 LEB128 overflow")
        if (byte & 0x80) == 0:
            return pos
        shift += 7
    raise ValueError("wasm u64 LEB128 overflow")


def skip_s33_leb128(buf: bytes, pos: int, end: int) -> int:
    shift = 0
    for _ in range(5):
        if pos >= end:
            raise ValueError("truncated wasm s33 LEB128")
        byte = buf[pos]
        pos += 1
        if shift == 28:
            if (byte & 0x80) != 0:
                raise ValueError("wasm s33 LEB128 overflow")
            expected_hi = 0x60 if (byte & 0x10) != 0 else 0x00
            if (byte & 0x60) != expected_hi:
                raise ValueError("wasm s33 LEB128 overflow")
            return pos
        if (byte & 0x80) == 0:
            return pos
        shift += 7
    raise ValueError("wasm s33 LEB128 overflow")


def skip_ref_type(buf: bytes, pos: int, end: int) -> int:
    if pos >= end:
        raise ValueError("truncated wasm reference type")
    byte = buf[pos]
    pos += 1
    if 0x69 <= byte <= 0x74:
        return pos
    if byte in (0x63, 0x64):
        return skip_s33_leb128(buf, pos, end)
    raise ValueError(f"unsupported wasm reference type: 0x{byte:02x}")


def skip_val_type(buf: bytes, pos: int, end: int) -> int:
    if pos >= end:
        raise ValueError("truncated wasm value type")
    byte = buf[pos]
    if 0x7B <= byte <= 0x7F:
        return pos + 1
    return skip_ref_type(buf, pos, end)


def skip_limits(buf: bytes, pos: int, end: int, *, is_memory: bool) -> int:
    if pos >= end:
        raise ValueError("truncated wasm limits")
    flags = buf[pos]
    pos += 1
    allowed_mask = 0x0F if is_memory else 0x05
    if flags & ~allowed_mask:
        kind_label = "memory" if is_memory else "table"
        raise ValueError(f"unsupported wasm {kind_label} limits flags: 0x{flags:02x}")
    has_max = bool(flags & 0x01)
    is_shared = bool(flags & 0x02)
    is_64 = bool(flags & 0x04)
    has_page_size = bool(flags & 0x08)
    if is_shared and not has_max:
        raise ValueError("invalid wasm shared limits without maximum")
    pos = skip_u64_leb128(buf, pos, end) if is_64 else read_u32_leb128(buf, pos, end)[1]
    if has_max:
        pos = skip_u64_leb128(buf, pos, end) if is_64 else read_u32_leb128(buf, pos, end)[1]
    if has_page_size:
        page_size_log2, pos = read_u32_leb128(buf, pos, end)
        if page_size_log2 not in (0, 16):
            raise ValueError(f"unsupported wasm memory page size exponent: {page_size_log2}")
    return pos


def skip_import_desc(buf: bytes, pos: int, end: int) -> int:
    if pos >= end:
        raise ValueError("truncated wasm import descriptor")
    kind = buf[pos]
    pos += 1
    if kind == 0x00:
        _, pos = read_u32_leb128(buf, pos, end)
        return pos
    if kind == 0x01:
        pos = skip_ref_type(buf, pos, end)
        return skip_limits(buf, pos, end, is_memory=False)
    if kind == 0x02:
        return skip_limits(buf, pos, end, is_memory=True)
    if kind == 0x03:
        pos = skip_val_type(buf, pos, end)
        if pos >= end:
            raise ValueError("truncated wasm global mutability")
        mut = buf[pos]
        if mut not in (0x00, 0x01):
            raise ValueError(f"invalid wasm global mutability: 0x{mut:02x}")
        return pos + 1
    if kind == 0x04:
        if pos >= end:
            raise ValueError("truncated wasm tag attribute")
        attr = buf[pos]
        if attr != 0x00:
            raise ValueError(f"unsupported wasm tag attribute: 0x{attr:02x}")
        _, pos = read_u32_leb128(buf, pos + 1, end)
        return pos
    raise ValueError(f"unsupported wasm import kind: 0x{kind:02x}")


def resolve_snippet_file(snippets_dir: pathlib.Path, folder: str, rel_path: str) -> pathlib.Path:
    if not folder or folder in (".", "..") or "/" in folder or "\\" in folder:
        raise ValueError(f"invalid snippet folder name: {folder!r}")
    parts = pathlib.PurePosixPath(rel_path).parts
    if not parts or rel_path.startswith("/") or "\\" in rel_path or any(p in ("", ".", "..") for p in parts):
        raise ValueError(f"invalid snippet relative path: {rel_path!r}")
    target = (snippets_dir / folder).joinpath(*parts)
    if not target.is_file():
        raise ValueError(f"missing snippet file: snippets/{folder}/{rel_path}")
    return target


def rewrite_wasm_snippet_imports(
    buf: bytes,
    renames: dict[str, str],
    valid_dirs: set[str] | None = None,
    snippets_dir: pathlib.Path | None = None,
) -> tuple[bytes, bool]:
    if len(buf) < 8 or buf[:4] != WASM_MAGIC:
        raise ValueError("invalid wasm module: bad magic header")
    if buf[4:8] != WASM_VERSION:
        raise ValueError("invalid wasm module: unsupported version")

    out = bytearray(buf[:8])
    pos = 8
    total = len(buf)
    seen_import_section = False
    changed = False

    while pos < total:
        section_start = pos
        sid = buf[pos]
        if sid > 13:
            raise ValueError(f"unsupported wasm section id: {sid}")
        pos += 1
        section_size, payload_start = read_u32_leb128(buf, pos, total)
        payload_end = payload_start + section_size
        if payload_end > total:
            raise ValueError(f"truncated wasm section {sid}")

        if sid != 2:
            out.extend(buf[section_start:payload_end])
            pos = payload_end
            continue

        if seen_import_section:
            raise ValueError("duplicate wasm import section")
        seen_import_section = True

        import_count, q = read_u32_leb128(buf, payload_start, payload_end)
        new_payload = bytearray(encode_u32_leb128(import_count))
        section_changed = False

        for _ in range(import_count):
            mod_len, q = read_u32_leb128(buf, q, payload_end)
            mod_end = q + mod_len
            if mod_end > payload_end:
                raise ValueError("truncated wasm import module name")
            try:
                mod_name = buf[q:mod_end].decode("utf-8")
            except UnicodeDecodeError as exc:
                raise ValueError("invalid UTF-8 in wasm import module name") from exc
            q = mod_end

            field_len_start = q
            field_len, q = read_u32_leb128(buf, q, payload_end)
            field_end = q + field_len
            if field_end > payload_end:
                raise ValueError("truncated wasm import field name")
            try:
                buf[q:field_end].decode("utf-8")
            except UnicodeDecodeError as exc:
                raise ValueError("invalid UTF-8 in wasm import field name") from exc
            q = field_end

            q = skip_import_desc(buf, q, payload_end)
            rest_bytes = buf[field_len_start:q]

            new_mod_name = mod_name
            if mod_name.startswith("./snippets/") or mod_name.startswith("snippets/"):
                prefix_slash = "./snippets/" if mod_name.startswith("./snippets/") else "snippets/"
                tail = mod_name[len(prefix_slash):]
                if "/" not in tail:
                    raise ValueError(f"malformed wasm snippet import module: {mod_name!r}")
                folder, rel = tail.split("/", 1)
                if not folder or not rel:
                    raise ValueError(f"malformed wasm snippet import module: {mod_name!r}")
                new_folder = renames.get(folder, folder)
                if valid_dirs is not None and new_folder not in valid_dirs:
                    raise ValueError(f"unresolved wasm snippet import module: {mod_name!r} -> {new_folder!r}")
                if snippets_dir is not None:
                    resolve_snippet_file(snippets_dir, new_folder, rel)
                if new_folder != folder:
                    new_mod_name = f"{prefix_slash}{new_folder}/{rel}"
                    section_changed = True

            new_mod_raw = new_mod_name.encode("utf-8")
            new_payload.extend(encode_u32_leb128(len(new_mod_raw)))
            new_payload.extend(new_mod_raw)
            new_payload.extend(rest_bytes)

        if q != payload_end:
            raise ValueError("trailing bytes in wasm import section")

        if section_changed:
            out.append(2)
            out.extend(encode_u32_leb128(len(new_payload)))
            out.extend(new_payload)
            changed = True
        else:
            out.extend(buf[section_start:payload_end])

        pos = payload_end

    return (bytes(out) if changed else buf), changed


def content_address_snippets_dir(bindgen_dir: pathlib.Path, out_name: str) -> dict[str, str]:
    snippets_dir = bindgen_dir / "snippets"
    if snippets_dir.is_symlink():
        raise ValueError(
            f"refusing symlink in wasm-bindgen snippets: {snippets_dir.relative_to(bindgen_dir).as_posix()}"
        )
    if snippets_dir.exists() and not snippets_dir.is_dir():
        raise ValueError(
            f"wasm-bindgen snippets path is not a directory: {snippets_dir.relative_to(bindgen_dir).as_posix()}"
        )

    renames: dict[str, str] = {}
    valid_dirs: set[str] = set()

    if snippets_dir.is_dir():
        for dirpath, dirnames, filenames in os.walk(snippets_dir, followlinks=False):
            for name in sorted(dirnames) + sorted(filenames):
                p = pathlib.Path(dirpath) / name
                if p.is_symlink():
                    raise ValueError(
                        f"refusing symlink in wasm-bindgen snippets: {p.relative_to(bindgen_dir).as_posix()}"
                    )

        staged: list[tuple[pathlib.Path, str, str]] = []
        entries = sorted(
            (d for d in snippets_dir.iterdir() if d.is_dir()),
            key=lambda d: d.name,
        )
        stage_idx = 0
        for d in entries:
            digest = hash_tree(d)
            prefix = re.sub(r"-[0-9a-f]{16}$", "", d.name)
            new_name = f"{prefix}-{digest}"
            if new_name == d.name:
                continue
            while True:
                stage_path = snippets_dir / f".stage-{stage_idx}"
                stage_idx += 1
                if not stage_path.exists() and not stage_path.is_symlink():
                    break
            d.rename(stage_path)
            staged.append((stage_path, d.name, new_name))
            renames[d.name] = new_name

        for stage_path, _old_name, new_name in staged:
            target = snippets_dir / new_name
            if target.exists():
                shutil.rmtree(stage_path)
            else:
                stage_path.rename(target)

        valid_dirs = {d.name for d in snippets_dir.iterdir() if d.is_dir()}

    def _replace_snippet(match: re.Match[str]) -> str:
        quote, prefix, folder, rel = _unpack_snippet_match(match)
        return f"{quote}{prefix}{renames.get(folder, folder)}/{rel}{quote}"

    for fname in (f"{out_name}.js", f"{out_name}.d.ts"):
        fpath = bindgen_dir / fname
        if not fpath.is_file():
            continue
        text = fpath.read_text(encoding="utf-8")
        updated = SNIPPET_SPEC_RE.sub(_replace_snippet, text) if renames else text
        for m in SNIPPET_SPEC_RE.finditer(updated):
            _quote, prefix, folder, rel = _unpack_snippet_match(m)
            if folder not in valid_dirs:
                raise ValueError(f"unresolved snippet import {prefix}{folder}/{rel!r} in {fname}")
            resolve_snippet_file(snippets_dir, folder, rel)
        if updated != text:
            fpath.write_text(updated, encoding="utf-8", newline="\n")

    wasm_path = bindgen_dir / f"{out_name}_bg.wasm"
    if not wasm_path.is_file():
        raise ValueError(f"missing wasm binary beside snippets: {wasm_path.name}")
    wasm_bytes = wasm_path.read_bytes()
    updated_wasm, wasm_changed = rewrite_wasm_snippet_imports(
        wasm_bytes,
        renames,
        valid_dirs=valid_dirs,
        snippets_dir=snippets_dir if snippets_dir.is_dir() else None,
    )
    if wasm_changed:
        wasm_path.write_bytes(updated_wasm)

    return renames


def main(argv: list[str]) -> int:
    if len(argv) != 3:
        sys.stderr.write("usage: content_address_snippets <bindgen_dir> <out_name>\n")
        return 2
    try:
        content_address_snippets_dir(pathlib.Path(argv[1]), argv[2])
    except ValueError as exc:
        sys.stderr.write(f"{exc}\n")
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
PY
}

DEFAULT_WASM_FEATURES_JSON='["mutable-globals","sign-ext","nontrapping-float-to-int","multivalue","bulk-memory","reference-types"]'

# Scans a pre-bindgen `.wasm` binary's `"target_features"` custom section(s) and prints the
# merged, canonically ordered JSON array of required WebAssembly probe keys (always starting from
# DEFAULT_WASM_FEATURES_JSON). Used (`+`, 0x2b) and required (`=`, 0x3d) entries matching known
# VM feature probes are added; disallowed (`-`) and unknown/non-VM flags are ignored.
collect_wasm_features() {
    local existing_json=${1:-} wasm_path=${2:-} out_val
    out_val=$(py_lf - "$existing_json" "$wasm_path" <<'PY'
import json, pathlib, sys

DEFAULTS = [
    "mutable-globals",
    "sign-ext",
    "nontrapping-float-to-int",
    "multivalue",
    "bulk-memory",
    "reference-types",
]
OPTIONAL_MAP = {
    "extended-const": "extended-const",
    "simd128": "simd128",
    "relaxed-simd": "relaxed-simd",
    "tail-call": "tail-call",
    "exception-handling": "exception-handling",
    "atomics": "threads",
    "wide-arithmetic": "wide-arithmetic",
}
CANONICAL_ORDER = DEFAULTS + [
    "extended-const",
    "simd128",
    "relaxed-simd",
    "tail-call",
    "exception-handling",
    "threads",
    "wide-arithmetic",
]
ALLOWED = set(CANONICAL_ORDER)

present = set(DEFAULTS)
existing_raw = sys.argv[1].strip()
if existing_raw:
    for item in json.loads(existing_raw):
        if isinstance(item, str) and item in ALLOWED:
            present.add(item)


def read_u32(buf: bytes, pos: int, end: int):
    val = 0
    shift = 0
    for i in range(5):
        if pos >= end:
            return None, end
        byte = buf[pos]
        pos += 1
        if i == 4 and (byte & 0xF0):
            return None, end
        val |= (byte & 0x7F) << shift
        if not (byte & 0x80):
            return val, pos
        shift += 7
    return None, end


wasm_arg = sys.argv[2]
if wasm_arg:
    data = pathlib.Path(wasm_arg).read_bytes()
    if len(data) >= 8 and data[:8] == b"\x00asm\x01\x00\x00\x00":
        pos = 8
        n = len(data)
        while pos < n:
            sec_id = data[pos]
            pos += 1
            sec_size, pos = read_u32(data, pos, n)
            if sec_size is None:
                break
            sec_end = pos + sec_size
            if sec_end > n:
                break
            if sec_id == 0:
                name_len, p = read_u32(data, pos, sec_end)
                if name_len is not None and p + name_len <= sec_end and data[p:p + name_len] == b"target_features":
                    p += name_len
                    count, p = read_u32(data, p, sec_end)
                    if count is not None:
                        for _ in range(count):
                            if p >= sec_end:
                                break
                            prefix = data[p]
                            p += 1
                            feat_len, p = read_u32(data, p, sec_end)
                            if feat_len is None or p + feat_len > sec_end:
                                break
                            feat = data[p:p + feat_len].decode("utf-8", errors="replace")
                            p += feat_len
                            if prefix in (0x2B, 0x3D):
                                mapped = OPTIONAL_MAP.get(feat)
                                if mapped is not None:
                                    present.add(mapped)
            pos = sec_end

print(json.dumps([f for f in CANONICAL_ORDER if f in present], separators=(",", ":")))
PY
) || return 1
    printf '%s\n' "${out_val%$'\r'}"
}

stamp_loader_versions() {
    local dir=$1 wasm_features_json=${2:-$DEFAULT_WASM_FEATURES_JSON}
    local webgpu_js webgpu_wasm webgl_js webgl_wasm
    local chunk_loader_hash="" webgpu_manifest="" webgl_manifest=""
    webgpu_js=$(file_sha256_16 "$dir/app.js") || return 1
    webgpu_wasm=$(file_sha256_16 "$dir/app_bg.wasm") || return 1
    webgl_js=$(file_sha256_16 "$dir/app-webgl.js") || return 1
    webgl_wasm=$(file_sha256_16 "$dir/app-webgl_bg.wasm") || return 1
    if $split; then
        chunk_loader_hash=$(file_sha256_16 "$dir/chunk-loader.js") || return 1
        webgpu_manifest=$(file_sha256_16 "$dir/split-manifest.json") || return 1
        webgl_manifest=$(file_sha256_16 "$dir/split-manifest-webgl.json") || return 1
    fi
    python3 - "$dir/loader.js" "$webgpu_js" "$webgpu_wasm" "$webgl_js" "$webgl_wasm" \
        "$chunk_loader_hash" "$webgpu_manifest" "$webgl_manifest" "$wasm_features_json" "$immutable" <<'PY'
import json, pathlib, sys

loader_path = pathlib.Path(sys.argv[1])
versions = {
    "webgpu": {"js": sys.argv[2], "wasm": sys.argv[3]},
    "webgl": {"js": sys.argv[4], "wasm": sys.argv[5]},
}
chunk_loader_hash, webgpu_manifest, webgl_manifest = sys.argv[6], sys.argv[7], sys.argv[8]
if chunk_loader_hash or webgpu_manifest or webgl_manifest:
    versions = {
        "chunkLoader": chunk_loader_hash,
        "webgpu": {"js": sys.argv[2], "wasm": sys.argv[3], "manifest": webgpu_manifest},
        "webgl": {"js": sys.argv[4], "wasm": sys.argv[5], "manifest": webgl_manifest},
    }
if sys.argv[10] == "true":
    versions["immutable"] = True
wasm_features = json.loads(sys.argv[9])
if not isinstance(wasm_features, list):
    sys.exit(f"expected JSON array for wasm features, got {type(wasm_features).__name__}")
src = loader_path.read_text(encoding="utf-8")
for placeholder, value in (
    ("const BUILD_VERSIONS = null;", versions),
    ("const BUILD_WASM_FEATURES = null;", wasm_features),
):
    count = src.count(placeholder)
    if count != 1:
        sys.exit(f"expected exactly 1 {placeholder!r} placeholder in {loader_path}, found {count}")
    prefix = placeholder[:-len("null;")]
    replacement = prefix + json.dumps(value, separators=(",", ":")) + ";"
    src = src.replace(placeholder, replacement, 1)
loader_path.write_text(src, encoding="utf-8", newline="\n")
PY
}

build_wasm_variant() {
    local out_name=$1 next_dir=$2 run_wasm_opt=$3 named_copy=$4 run_esbuild=$5
    shift 5
    local extra=()
    if (($#)); then
        extra=("$@")
    fi
    local -a cargo_env=()
    if [[ $out_name == app-webgl && -n $webgl_lto ]]; then
        cargo_env+=(CARGO_PROFILE_RELEASE_LTO="$webgl_lto")
    fi
    local extra_rustflags=""
    if [[ -n $strip_panics_rustflags ]]; then
        extra_rustflags="$strip_panics_rustflags"
    fi
    if [[ -n $build_std_rustflags ]]; then
        extra_rustflags="${extra_rustflags:+${extra_rustflags} }$build_std_rustflags"
    fi
    if [[ -n $extra_rustflags ]]; then
        cargo_env+=(RUSTFLAGS="${RUSTFLAGS:+${RUSTFLAGS} }$extra_rustflags")
    fi
    if ((${#cargo_env[@]})); then
        env "${cargo_env[@]}" \
            "$cargo" build -p "$package" --target wasm32-unknown-unknown "${build[@]}" ${build_std_cargo_args[@]+"${build_std_cargo_args[@]}"} ${features[@]+"${features[@]}"} ${extra[@]+"${extra[@]}"} "${args[@]}" || return 1
    else
        "$cargo" build -p "$package" --target wasm32-unknown-unknown "${build[@]}" ${build_std_cargo_args[@]+"${build_std_cargo_args[@]}"} ${features[@]+"${features[@]}"} ${extra[@]+"${extra[@]}"} "${args[@]}" || return 1
    fi
    if [[ ! -f $artifact ]]; then
        echo "cargo finished but $artifact is missing. If cargo ran on another machine, set CARGO to a local cargo binary." >&2
        return 1
    fi
    build_wasm_features=$(collect_wasm_features "${build_wasm_features:-$DEFAULT_WASM_FEATURES_JSON}" "$artifact") || return 1
    # A release build drops the function-name section (over 40% of an unoptimized wasm); a `--dev`
    # build, or `--names` for profiling, keeps it so panics and profiles name their functions.
    # `--size-report` keeps the name section on a temporary copy so the shipped wasm stays stripped.
    local keep_names=false need_named_copy=false
    ($dev || $names) && keep_names=true
    [[ -n $named_copy ]] && need_named_copy=true
    local bindgen_dir="$next_dir/.bindgen-$out_name"
    rm -rf "$bindgen_dir" || return 1
    mkdir -p "$bindgen_dir" || return 1
    local bindgen_input="$artifact"
    local stripped_artifact=""
    if $strip_panics; then
        stripped_artifact="$next_dir/.strip-panics-$out_name.wasm"
        run_rune_strip_panics "$artifact" -o "$stripped_artifact" || { rm -rf "$bindgen_dir" "$stripped_artifact"; return 1; }
        bindgen_input="$stripped_artifact"
    fi
    local bindgen=(--target web --out-dir "$bindgen_dir" --out-name "$out_name")
    ($keep_names || $need_named_copy) || bindgen+=(--remove-name-section)
    wasm-bindgen "${bindgen[@]}" "$bindgen_input" || { rm -rf "$bindgen_dir" "$stripped_artifact"; return 1; }
    [[ -n $stripped_artifact ]] && rm -f "$stripped_artifact"
    patch_wasm_bindgen_release "$bindgen_dir/${out_name}.js" "$bindgen_dir/${out_name}.d.ts" || { rm -rf "$bindgen_dir"; return 1; }
    if $run_esbuild; then
        minify_bindgen_js "$bindgen_dir" "$out_name" || { rm -rf "$bindgen_dir"; return 1; }
    fi
    content_address_snippets "$bindgen_dir" "$out_name" || { rm -rf "$bindgen_dir"; return 1; }
    if [[ -d "$bindgen_dir/snippets" ]]; then
        local snip snip_name
        for snip in "$bindgen_dir/snippets"/*; do
            [[ -e $snip ]] || continue
            mkdir -p "$next_dir/snippets" || { rm -rf "$bindgen_dir"; return 1; }
            snip_name=$(basename "$snip") || { rm -rf "$bindgen_dir"; return 1; }
            if [[ ! -e "$next_dir/snippets/$snip_name" ]]; then
                mv "$snip" "$next_dir/snippets/$snip_name" || { rm -rf "$bindgen_dir"; return 1; }
            fi
        done
        rm -rf "$bindgen_dir/snippets" || { rm -rf "$bindgen_dir"; return 1; }
    fi
    local item
    for item in "$bindgen_dir"/*; do
        [[ -e $item ]] || continue
        mv -f "$item" "$next_dir/" || { rm -rf "$bindgen_dir"; return 1; }
    done
    rm -rf "$bindgen_dir" || return 1
    if $strip_panics; then
        local dce_keep_names=false
        ($keep_names || $need_named_copy) && dce_keep_names=true
        run_wasm_opt_dce "$next_dir/${out_name}_bg.wasm" "$dce_keep_names" || return 1
    fi
    if $run_wasm_opt; then
        local opt_keep_names=false strip_for_measure=false
        ($keep_names || $need_named_copy) && opt_keep_names=true
        ($need_named_copy && ! $keep_names) && strip_for_measure=true
        optimize_wasm_file "$next_dir/${out_name}_bg.wasm" "$opt_keep_names" "$strip_for_measure" true || return 1
    fi
    if $need_named_copy; then
        cp "$next_dir/${out_name}_bg.wasm" "$named_copy" || { rm -f "$named_copy"; return 1; }
        strip_wasm_name_section "$named_copy" "$next_dir/${out_name}_bg.wasm" || { rm -f "$named_copy"; return 1; }
    fi
}

# Copies finalized split chunk files and writes $manifest_name in $next_dir with
# main.file = "${out_name}_bg.wasm" and populated raw_bytes / brotli_bytes for every module.
publish_split_artifacts_to_stage() {
    local split_stage=$1 next_dir=$2 out_name=${3:-app} manifest_name=${4:-split-manifest.json}
    local chunk_list
    chunk_list=$(py_lf - "$split_stage/split-manifest.json" <<'PY'
import json, pathlib, sys

manifest = json.loads(pathlib.Path(sys.argv[1]).read_text(encoding="utf-8"))
def check_rel(name):
    if not isinstance(name, str) or not name or "/" in name or "\\" in name or name in (".", "..") or ".." in name:
        sys.exit(f"unsafe filename in split-manifest.json: {name!r}")
    return name

files = []
shared = manifest.get("shared")
if isinstance(shared, dict) and shared.get("file"):
    files.append(check_rel(shared["file"]))
for chunk in manifest.get("chunks") or []:
    files.append(check_rel(chunk["file"]))
for f in files:
    print(f)
PY
) || return 1
    local f
    while IFS= read -r f; do
        f=${f%$'\r'}
        [[ -n $f ]] || continue
        cp "$split_stage/$f" "$next_dir/$f" || return 1
    done <<< "$chunk_list"

    # Write finalized $manifest_name with main.file updated to ${out_name}_bg.wasm and
    # brotli_bytes populated for every artifact.
    local helper="$script_dir/wasm-size-report.mjs" py_helper="$script_dir/wasm-size-report.py"
    local br_runner=()
    if ! { ( $split_fast || $dev ) && ! $size_report && ! $precompress_br; }; then
        if [[ -f $helper ]] && command -v node >/dev/null 2>&1; then
            br_runner=(node "$helper")
        elif [[ -f $helper ]] && command -v bun >/dev/null 2>&1; then
            br_runner=(bun "$helper")
        else
            br_runner=(python3 "$py_helper")
        fi
    fi
    python3 - "$split_stage/split-manifest.json" "$next_dir" "${out_name}_bg.wasm" "$manifest_name" ${br_runner[@]+"${br_runner[@]}"} <<'PY'
import hashlib, json, pathlib, subprocess, sys

src_manifest = pathlib.Path(sys.argv[1])
next_dir = pathlib.Path(sys.argv[2])
main_wasm_name = sys.argv[3]
manifest_name = sys.argv[4]
br_cmd = sys.argv[5:]
manifest = json.loads(src_manifest.read_text(encoding="utf-8"))

def measure_br(path: pathlib.Path):
    if not br_cmd:
        return None
    r = subprocess.run([*br_cmd, "--brotli-size", str(path)], capture_output=True, text=True)
    if r.returncode == 0:
        try:
            return int(r.stdout.strip())
        except ValueError:
            return None
    return None

main_obj = manifest.get("main")
if isinstance(main_obj, dict):
    main_obj["file"] = main_wasm_name
    main_path = next_dir / main_wasm_name
    main_bytes = main_path.read_bytes()
    main_obj["raw_bytes"] = len(main_bytes)
    main_obj["sha256"] = hashlib.sha256(main_bytes).hexdigest()
    br = measure_br(main_path)
    if br is not None:
        main_obj["brotli_bytes"] = br

def refresh_chunk(entry):
    if not isinstance(entry, dict) or not entry.get("file"):
        return
    p = next_dir / entry["file"]
    if p.is_file():
        data = p.read_bytes()
        entry["raw_bytes"] = len(data)
        entry["sha256"] = hashlib.sha256(data).hexdigest()
        br = measure_br(p)
        if br is not None:
            entry["brotli_bytes"] = br

refresh_chunk(manifest.get("shared"))
for chunk in manifest.get("chunks") or []:
    refresh_chunk(chunk)

(next_dir / manifest_name).write_text(
    json.dumps(manifest, indent=2) + "\n",
    encoding="utf-8",
    newline="\n",
)
PY
}

optimize_split_chunk() {
    local chunk_path=$1 keep_names=$2 run_wasm_opt=$3
    if $strip_panics; then
        run_rune_strip_panics --allow-unnamed "$chunk_path" -o "${chunk_path}.nopanic" || { rm -f "${chunk_path}.nopanic"; return 1; }
        mv -f "${chunk_path}.nopanic" "$chunk_path" || { rm -f "${chunk_path}.nopanic"; return 1; }
    fi
    if ! $keep_names; then
        strip_wasm_name_section "$chunk_path" "${chunk_path}.stripped" || { rm -f "${chunk_path}.stripped"; return 1; }
        mv "${chunk_path}.stripped" "$chunk_path" || { rm -f "${chunk_path}.stripped"; return 1; }
    fi
    if $strip_panics; then
        run_wasm_opt_dce "$chunk_path" "$keep_names" || return 1
    fi
    if $run_wasm_opt; then
        optimize_wasm_file "$chunk_path" "$keep_names" false true || return 1
    fi
}

# Optimizes split chunks (shared + feature chunks) across a Bash 3.2-compatible bounded worker pool.
# Strips each chunk's name section before transfer-size measurement when --names is off so
# unoptimized and wasm-opt candidates are compared on exact delivered bytes. Each worker writes
# only to per-chunk scratch paths (<chunk>.stripped, <chunk>.opt.wasm, <chunk>.trial-*.wasm),
# buffers output for deterministic replay in chunk order, and sets BINARYEN_CORES=1 when running
# concurrently to avoid N x N thread oversubscription while leaving main.wasm with full cores.
optimize_split_chunks() {
    local split_stage=$1 keep_names=$2 run_wasm_opt=$3
    shift 3
    local max_jobs=""
    if [[ -n ${RUNE_WEB_OPT_JOBS+x} ]]; then
        max_jobs=$RUNE_WEB_OPT_JOBS
        if [[ ! $max_jobs =~ ^[1-9][0-9]*$ ]] || (( ${#max_jobs} > 6 )); then
            echo "invalid RUNE_WEB_OPT_JOBS: $max_jobs (expected positive integer <= 999999)" >&2
            return 1
        fi
    else
        local detected=""
        if command -v nproc >/dev/null 2>&1; then
            detected=$(nproc 2>/dev/null || true)
        fi
        if [[ -z $detected ]] && command -v sysctl >/dev/null 2>&1; then
            detected=$(sysctl -n hw.ncpu 2>/dev/null || true)
        fi
        detected=${detected%$'\r'}
        if [[ -z $detected ]]; then
            detected=${NUMBER_OF_PROCESSORS:-}
            detected=${detected%$'\r'}
        fi
        if [[ ! $detected =~ ^[1-9][0-9]*$ ]] || (( ${#detected} > 6 )); then
            detected=4
        fi
        max_jobs=$detected
    fi
    local -a chunk_files=()
    if (($#)); then
        chunk_files=("$@")
    fi
    local chunk_count=${#chunk_files[@]}
    if (( chunk_count == 0 )); then
        return 0
    fi
    local cf chunk_path
    for cf in ${chunk_files[@]+"${chunk_files[@]}"}; do
        chunk_path="$split_stage/$cf"
        if [[ ! -f $chunk_path ]]; then
            echo "split chunk missing from stage: $chunk_path" >&2
            return 1
        fi
    done
    if $keep_names && ! $run_wasm_opt && ! $strip_panics; then
        return 0
    fi
    if (( max_jobs < 1 )); then
        max_jobs=1
    elif (( max_jobs > chunk_count )); then
        max_jobs=$chunk_count
    fi
    if (( max_jobs == 1 )); then
        for cf in ${chunk_files[@]+"${chunk_files[@]}"}; do
            optimize_split_chunk "$split_stage/$cf" "$keep_names" "$run_wasm_opt" || return 1
        done
        return 0
    fi
    local log_dir
    log_dir=$(mktemp -d "$split_stage/.opt-logs-XXXXXX") || return 1
    local -a active_pids=() remaining_pids=()
    local failed=0 idx=0 pid
    for cf in ${chunk_files[@]+"${chunk_files[@]}"}; do
        while (( ${#active_pids[@]} >= max_jobs )); do
            remaining_pids=()
            for pid in ${active_pids[@]+"${active_pids[@]}"}; do
                if kill -0 "$pid" 2>/dev/null; then
                    remaining_pids+=("$pid")
                elif ! wait "$pid"; then
                    failed=1
                fi
            done
            active_pids=(${remaining_pids[@]+"${remaining_pids[@]}"})
            if (( ${#active_pids[@]} >= max_jobs )); then
                sleep 0.05 2>/dev/null || sleep 1
            fi
        done
        if (( failed )); then
            break
        fi
        chunk_path="$split_stage/$cf"
        (
            export BINARYEN_CORES=1
            optimize_split_chunk "$chunk_path" "$keep_names" "$run_wasm_opt"
        ) >"$log_dir/$idx.out" 2>"$log_dir/$idx.err" &
        active_pids+=("$!")
        idx=$((idx + 1))
    done
    for pid in ${active_pids[@]+"${active_pids[@]}"}; do
        if ! wait "$pid"; then
            failed=1
        fi
    done
    local log_idx=0
    while (( log_idx < idx )); do
        if [[ -s "$log_dir/$log_idx.out" ]]; then
            cat "$log_dir/$log_idx.out"
        fi
        if [[ -s "$log_dir/$log_idx.err" ]]; then
            cat "$log_dir/$log_idx.err" >&2
        fi
        log_idx=$((log_idx + 1))
    done
    if ! rm -rf "$log_dir"; then
        failed=1
    fi
    if (( failed )); then
        return 1
    fi
}

build_split_wasm() {
    local out_name=$1 next_dir=$2 run_wasm_opt=$3 named_copy=$4 run_esbuild=$5
    shift 5
    local extra=()
    if (($#)); then
        extra=("$@")
    fi
    local manifest_name="split-manifest.json" chunk_tag=""
    if [[ $out_name == app-webgl ]]; then
        manifest_name="split-manifest-webgl.json"
        chunk_tag="webgl"
    fi
    # Scope wasm-split (and optional --build-std) RUSTFLAGS strictly to the wasm32 target build
    # so host invocations like `cargo run -p rune-cli -- split` never inherit wasm-ld or nightly flags.
    local split_rustflags="${RUSTFLAGS:-} --cfg rune_wasm_split -C link-arg=--emit-relocs -C link-arg=--no-merge-data-segments"
    if [[ -n $strip_panics_rustflags ]]; then
        split_rustflags="$split_rustflags $strip_panics_rustflags"
    fi
    if [[ -n $build_std_rustflags ]]; then
        split_rustflags="$split_rustflags $build_std_rustflags"
    fi
    if [[ $out_name == app-webgl ]]; then
        local gl_lto=${webgl_lto:-thin}
        CARGO_PROFILE_RELEASE_LTO="$gl_lto" \
            RUSTFLAGS="$split_rustflags" \
            "$cargo" build -p "$package" --target wasm32-unknown-unknown "${build[@]}" ${build_std_cargo_args[@]+"${build_std_cargo_args[@]}"} ${features[@]+"${features[@]}"} ${extra[@]+"${extra[@]}"} "${args[@]}" || return 1
    else
        RUSTFLAGS="$split_rustflags" \
            "$cargo" build -p "$package" --target wasm32-unknown-unknown "${build[@]}" ${build_std_cargo_args[@]+"${build_std_cargo_args[@]}"} ${features[@]+"${features[@]}"} ${extra[@]+"${extra[@]}"} "${args[@]}" || return 1
    fi
    if [[ ! -f $artifact ]]; then
        echo "cargo finished but $artifact is missing. If cargo ran on another machine, set CARGO to a local cargo binary." >&2
        return 1
    fi
    build_wasm_features=$(collect_wasm_features "${build_wasm_features:-$DEFAULT_WASM_FEATURES_JSON}" "$artifact") || return 1
    local split_stage="$next_dir/.split-$out_name"
    rm -rf "$split_stage" || return 1
    mkdir -p "$split_stage" || return 1
    if $split_instrument; then
        local inst_wasm="$split_stage/instrumented.wasm"
        run_rune_split --instrument "$artifact" -o "$inst_wasm" || { rm -rf "$split_stage"; return 1; }
        if [[ ! -f "$inst_wasm" ]]; then
            echo "rune split --instrument finished but $inst_wasm is missing" >&2
            rm -rf "$split_stage"
            return 1
        fi
        local keep_names=false need_named_copy=false
        ($dev || $names) && keep_names=true
        [[ -n $named_copy ]] && need_named_copy=true
        local bindgen_dir="$next_dir/.bindgen-$out_name"
        rm -rf "$bindgen_dir" || { rm -rf "$split_stage"; return 1; }
        mkdir -p "$bindgen_dir" || { rm -rf "$split_stage"; return 1; }
        # --keep-lld-exports preserves __rune_profile_* (and any #[rune::split] entrypoints) on init()'s exports.
        local bindgen=(--target web --keep-lld-exports --out-dir "$bindgen_dir" --out-name "$out_name")
        ($keep_names || $need_named_copy) || bindgen+=(--remove-name-section)
        wasm-bindgen "${bindgen[@]}" "$inst_wasm" || { rm -rf "$bindgen_dir" "$split_stage"; return 1; }
        patch_wasm_bindgen_release "$bindgen_dir/${out_name}.js" "$bindgen_dir/${out_name}.d.ts" || { rm -rf "$bindgen_dir" "$split_stage"; return 1; }
        if $run_esbuild; then
            minify_bindgen_js "$bindgen_dir" "$out_name" || { rm -rf "$bindgen_dir" "$split_stage"; return 1; }
        fi
        content_address_snippets "$bindgen_dir" "$out_name" || { rm -rf "$bindgen_dir" "$split_stage"; return 1; }
        if [[ -d "$bindgen_dir/snippets" ]]; then
            local snip snip_name
            for snip in "$bindgen_dir/snippets"/*; do
                [[ -e $snip ]] || continue
                mkdir -p "$next_dir/snippets" || { rm -rf "$bindgen_dir" "$split_stage"; return 1; }
                snip_name=$(basename "$snip") || { rm -rf "$bindgen_dir" "$split_stage"; return 1; }
                if [[ ! -e "$next_dir/snippets/$snip_name" ]]; then
                    mv "$snip" "$next_dir/snippets/$snip_name" || { rm -rf "$bindgen_dir" "$split_stage"; return 1; }
                fi
            done
            rm -rf "$bindgen_dir/snippets" || { rm -rf "$bindgen_dir" "$split_stage"; return 1; }
        fi
        local item
        for item in "$bindgen_dir"/*; do
            [[ -e $item ]] || continue
            mv -f "$item" "$next_dir/" || { rm -rf "$bindgen_dir" "$split_stage"; return 1; }
        done
        rm -rf "$bindgen_dir" || { rm -rf "$split_stage"; return 1; }
        if $run_wasm_opt; then
            local opt_keep_names=false strip_for_measure=false
            ($keep_names || $need_named_copy) && opt_keep_names=true
            ($need_named_copy && ! $keep_names) && strip_for_measure=true
            optimize_wasm_file "$next_dir/${out_name}_bg.wasm" "$opt_keep_names" "$strip_for_measure" true || { rm -rf "$split_stage"; return 1; }
        fi
        if $need_named_copy; then
            cp "$next_dir/${out_name}_bg.wasm" "$named_copy" || { rm -f "$named_copy"; rm -rf "$split_stage"; return 1; }
            strip_wasm_name_section "$named_copy" "$next_dir/${out_name}_bg.wasm" || { rm -f "$named_copy"; rm -rf "$split_stage"; return 1; }
        fi
        rm -rf "$split_stage" || return 1
        return 0
    fi
    local -a tag_args=() profile_args=()
    [[ -n $chunk_tag ]] && tag_args=(--chunk-tag "$chunk_tag")
    local prof_item
    for prof_item in ${split_profiles[@]+"${split_profiles[@]}"}; do
        profile_args+=(--profile "$prof_item")
    done
    for prof_item in ${split_keeps[@]+"${split_keeps[@]}"}; do
        profile_args+=(--keep "$prof_item")
    done
    if $split_no_default_keep; then
        profile_args+=(--no-default-keep)
    fi
    if [[ -n $split_max_chunk_bytes ]]; then
        profile_args+=(--max-chunk-bytes "$split_max_chunk_bytes")
    fi
    local -a split_extra_args=()
    if [[ "$stable_names" == true ]]; then split_extra_args+=(--stable-names); fi
    run_rune_split "$artifact" --out-dir "$split_stage" --pre-opt ${split_extra_args[@]+"${split_extra_args[@]}"} ${tag_args[@]+"${tag_args[@]}"} ${profile_args[@]+"${profile_args[@]}"} || { rm -rf "$split_stage"; return 1; }
    if [[ ! -f "$split_stage/split-manifest.json" ]]; then
        echo "rune split finished but $split_stage/split-manifest.json is missing" >&2
        rm -rf "$split_stage"
        return 1
    fi

    local pre_entries main_file
    pre_entries=$(py_lf - "$split_stage/split-manifest.json" <<'PY'
import json, pathlib, sys

manifest = json.loads(pathlib.Path(sys.argv[1]).read_text(encoding="utf-8"))
def check_rel(name):
    if not isinstance(name, str) or not name or "/" in name or "\\" in name or name in (".", "..") or ".." in name:
        sys.exit(f"unsafe filename in split-manifest.json: {name!r}")
    return name

main_obj = manifest.get("main") or {}
print("MAIN\t" + check_rel(main_obj.get("file", "main.wasm")))
shared = manifest.get("shared")
if isinstance(shared, dict) and shared.get("file"):
    print("CHUNK\t" + check_rel(shared["file"]))
for chunk in manifest.get("chunks") or []:
    print("CHUNK\t" + check_rel(chunk["file"]))
PY
) || { rm -rf "$split_stage"; return 1; }

    local -a chunk_files=()
    local kind_tag file_rel
    while IFS=$'\t' read -r kind_tag file_rel; do
        file_rel=${file_rel%$'\r'}
        if [[ $kind_tag == MAIN ]]; then
            main_file=$file_rel
        elif [[ $kind_tag == CHUNK && -n $file_rel ]]; then
            chunk_files+=("$file_rel")
        fi
    done <<< "$pre_entries"
    if [[ -z ${main_file:-} || ! -f "$split_stage/$main_file" ]]; then
        echo "rune split did not produce main wasm ($split_stage/${main_file:-main.wasm})" >&2
        rm -rf "$split_stage"
        return 1
    fi

    # Run wasm-bindgen --target web on main.wasm ONLY so JS snippet imports stay once in ${out_name}.js.
    local keep_names=false need_named_copy=false
    ($dev || $names) && keep_names=true
    [[ -n $named_copy ]] && need_named_copy=true
    local bindgen_dir="$next_dir/.bindgen-$out_name"
    rm -rf "$bindgen_dir" || { rm -rf "$split_stage"; return 1; }
    mkdir -p "$bindgen_dir" || { rm -rf "$split_stage"; return 1; }
    local bindgen=(--target web --keep-lld-exports --out-dir "$bindgen_dir" --out-name "$out_name")
    ($keep_names || $need_named_copy) || bindgen+=(--remove-name-section)
    if $strip_panics; then
        run_rune_strip_panics "$split_stage/$main_file" -o "$split_stage/${main_file}.nopanic" || { rm -rf "$bindgen_dir" "$split_stage"; return 1; }
        mv -f "$split_stage/${main_file}.nopanic" "$split_stage/$main_file" || { rm -rf "$bindgen_dir" "$split_stage"; return 1; }
    fi
    wasm-bindgen "${bindgen[@]}" "$split_stage/$main_file" || { rm -rf "$bindgen_dir" "$split_stage"; return 1; }
    patch_wasm_bindgen_release "$bindgen_dir/${out_name}.js" "$bindgen_dir/${out_name}.d.ts" "$bindgen_dir/${out_name}_bg.wasm.d.ts" "$artifact" "$split_stage/$main_file" || { rm -rf "$bindgen_dir" "$split_stage"; return 1; }
    if $run_esbuild; then
        minify_bindgen_js "$bindgen_dir" "$out_name" || { rm -rf "$bindgen_dir" "$split_stage"; return 1; }
    fi
    content_address_snippets "$bindgen_dir" "$out_name" || { rm -rf "$bindgen_dir" "$split_stage"; return 1; }
    if [[ -d "$bindgen_dir/snippets" ]]; then
        local snip snip_name
        for snip in "$bindgen_dir/snippets"/*; do
            [[ -e $snip ]] || continue
            mkdir -p "$next_dir/snippets" || { rm -rf "$bindgen_dir" "$split_stage"; return 1; }
            snip_name=$(basename "$snip") || { rm -rf "$bindgen_dir" "$split_stage"; return 1; }
            if [[ ! -e "$next_dir/snippets/$snip_name" ]]; then
                mv "$snip" "$next_dir/snippets/$snip_name" || { rm -rf "$bindgen_dir" "$split_stage"; return 1; }
            fi
        done
        rm -rf "$bindgen_dir/snippets" || { rm -rf "$bindgen_dir" "$split_stage"; return 1; }
    fi
    local item
    for item in "$bindgen_dir"/*; do
        [[ -e $item ]] || continue
        mv -f "$item" "$next_dir/" || { rm -rf "$bindgen_dir" "$split_stage"; return 1; }
    done
    rm -rf "$bindgen_dir" || { rm -rf "$split_stage"; return 1; }

    # Optimize main (${out_name}_bg.wasm) via --opt-level / --opt-by brotli|raw / default -Oz.
    # Runs before --finalize-manifest because build_id hashes main's post-opt bytes and wasm-opt
    # can strip the appended rune_build_id custom section.
    if $strip_panics; then
        local dce_keep_names=false
        ($keep_names || $need_named_copy) && dce_keep_names=true
        run_wasm_opt_dce "$next_dir/${out_name}_bg.wasm" "$dce_keep_names" || { rm -rf "$split_stage"; return 1; }
    fi
    if $run_wasm_opt; then
        local opt_keep_names=false strip_for_measure=false
        ($keep_names || $need_named_copy) && opt_keep_names=true
        ($need_named_copy && ! $keep_names) && strip_for_measure=true
        optimize_wasm_file "$next_dir/${out_name}_bg.wasm" "$opt_keep_names" "$strip_for_measure" true || { rm -rf "$split_stage"; return 1; }
    fi
    if $need_named_copy; then
        cp "$next_dir/${out_name}_bg.wasm" "$named_copy" || { rm -f "$named_copy"; rm -rf "$split_stage"; return 1; }
        strip_wasm_name_section "$named_copy" "$next_dir/${out_name}_bg.wasm" || { rm -f "$named_copy"; rm -rf "$split_stage"; return 1; }
    fi

    # Optimize every split chunk (shared + feature chunks) in parallel with bounded concurrency.
    optimize_split_chunks "$split_stage" "$keep_names" "$run_wasm_opt" ${chunk_files[@]+"${chunk_files[@]}"} || { rm -rf "$split_stage"; return 1; }

    # Synchronize post-opt main wasm into $split_stage, finalize content hashes + build_id,
    # then pull the stamped main wasm and finalized chunks into $next_dir.
    cp "$next_dir/${out_name}_bg.wasm" "$split_stage/$main_file" || { rm -rf "$split_stage"; return 1; }
    if ( $dev || $split_fast ) && ! $size_report && ! $precompress_br; then
        RUNE_SPLIT_SKIP_BROTLI=1 run_rune_split --finalize-manifest "$split_stage" ${tag_args[@]+"${tag_args[@]}"} || { rm -rf "$split_stage"; return 1; }
    else
        run_rune_split --finalize-manifest "$split_stage" ${tag_args[@]+"${tag_args[@]}"} || { rm -rf "$split_stage"; return 1; }
    fi
    cp "$split_stage/$main_file" "$next_dir/${out_name}_bg.wasm" || { rm -rf "$split_stage"; return 1; }
    publish_split_artifacts_to_stage "$split_stage" "$next_dir" "$out_name" "$manifest_name" || { rm -rf "$split_stage"; return 1; }
    rm -rf "$split_stage" || return 1
}

verify_dual_split_manifests() {
    local webgpu_manifest=$1 webgl_manifest=$2
    python3 - "$webgpu_manifest" "$webgl_manifest" <<'PY'
import json, pathlib, sys

gpu = json.loads(pathlib.Path(sys.argv[1]).read_text(encoding="utf-8"))
gl = json.loads(pathlib.Path(sys.argv[2]).read_text(encoding="utf-8"))
gpu_names = sorted(c["name"] for c in (gpu.get("chunks") or []))
gl_names = sorted(c["name"] for c in (gl.get("chunks") or []))
if gpu_names != gl_names:
    sys.exit(
        f"split chunk sets differ between WebGPU ({gpu_names}) and WebGL2 ({gl_names}); "
        "both variants must declare the exact same logical split chunks"
    )
PY
}

# Content-hashes any present side assets (`highlights.wasm`, `mermaid.wasm`, `spell.wasm`,
# `math/ratex-math.wasm.deflate`, `math/katex-fonts.pack.deflate`) and prepends plain-object
# `globalThis.__runeAssetUrls` onto `app*.js` ONLY when at least one side asset exists.
stamp_side_assets() {
    local next_dir=$1
    python3 - "$next_dir" <<'PY'
import hashlib, json, os, pathlib, sys

next_dir = pathlib.Path(sys.argv[1])
SIDE_SPECS = [
    ("highlights.wasm", "highlights", ".wasm"),
    ("mermaid.wasm", "mermaid", ".wasm"),
    ("spell.wasm", "spell", ".wasm"),
    ("math/ratex-math.wasm.deflate", "math/ratex-math", ".wasm.deflate"),
    ("math/katex-fonts.pack.deflate", "math/katex-fonts", ".pack.deflate"),
]

asset_urls = {}
for logical, stem, ext in SIDE_SPECS:
    src = next_dir / logical
    if not src.is_file():
        continue
    digest12 = hashlib.sha256(src.read_bytes()).hexdigest()[:12]
    hashed_rel = f"{stem}.{digest12}{ext}"
    dst = next_dir / hashed_rel
    os.replace(src, dst)
    asset_urls[logical] = hashed_rel

if not asset_urls:
    sys.exit(0)

prefix = (
    "globalThis.__runeAssetUrls = Object.assign(Object.create(null), "
    + json.dumps(asset_urls, sort_keys=True, separators=(",", ":"))
    + ", globalThis.__runeAssetUrls);\n"
)
for js_name in ("app.js", "app-webgl.js"):
    js_path = next_dir / js_name
    if js_path.is_file():
        body = js_path.read_text(encoding="utf-8")
        js_path.write_text(prefix + body, encoding="utf-8", newline="\n")
PY
}

# Writes deterministic `.br` (Brotli quality 11) and/or `.gz` (gzip level 9, mtime=0) siblings
# beside every non-empty `.wasm` and every `.js`/`.json` asset >= 1024 bytes in `$next_dir`.
# Uses the same Brotli encoder priority as `run_wasm_size_helper` (node -> bun -> Python brotli ->
# brotli CLI) so `.wasm.br` sizes match `split-manifest.json` and `--size-report` identically.
precompress_staged_assets() {
    local next_dir=$1 do_br=$2 do_gz=$3
    local br_backend="none"
    if [[ $do_br == true ]]; then
        if command -v node >/dev/null 2>&1; then
            br_backend="node"
        elif command -v bun >/dev/null 2>&1; then
            br_backend="bun"
        elif python3 -c 'import brotli' >/dev/null 2>&1; then
            br_backend="py-brotli"
        elif command -v brotli >/dev/null 2>&1; then
            br_backend="cli-brotli"
        else
            echo "error: --precompress (br) requires node, bun, Python's brotli module, or the brotli CLI on PATH (or pass --precompress=gz)" >&2
            return 1
        fi
    fi
    python3 - "$next_dir" "$do_br" "$do_gz" "$br_backend" <<'PY'
import gzip, json, os, pathlib, subprocess, sys

next_dir = pathlib.Path(sys.argv[1])
do_br = sys.argv[2] == "true"
do_gz = sys.argv[3] == "true"
br_backend = sys.argv[4]
MIN_TEXT_BYTES = 1024
SKIP_REL = {"assets.json", "index.html", "reload.js", "sw.js"}

targets = []
for dirpath, dirnames, filenames in os.walk(next_dir, followlinks=False):
    dirnames.sort()
    filenames.sort()
    for name in filenames:
        if name.startswith("."):
            continue
        p = pathlib.Path(dirpath) / name
        if p.is_symlink() or not p.is_file():
            continue
        rel = p.relative_to(next_dir).as_posix()
        if rel in SKIP_REL or rel.endswith(".d.ts"):
            continue
        ext = p.suffix.lower()
        if ext not in (".wasm", ".js", ".json"):
            continue
        size = p.stat().st_size
        if size == 0:
            continue
        if ext != ".wasm" and size < MIN_TEXT_BYTES:
            continue
        targets.append(p)

if do_gz:
    for p in targets:
        data = p.read_bytes()
        gz_path = pathlib.Path(str(p) + ".gz")
        gz_path.write_bytes(gzip.compress(data, compresslevel=9, mtime=0))

if do_br and targets:
    if br_backend in ("node", "bun"):
        js = (
            "const fs = require('node:fs');"
            "const zlib = require('node:zlib');"
            "const files = JSON.parse(fs.readFileSync(0, 'utf8'));"
            "for (const f of files) {"
            "  const data = fs.readFileSync(f);"
            "  const out = zlib.brotliCompressSync(data, {"
            "    params: { [zlib.constants.BROTLI_PARAM_QUALITY]: 11 },"
            "  });"
            "  fs.writeFileSync(f + '.br', out);"
            "}"
        )
        payload = json.dumps([str(p) for p in targets]).encode("utf-8")
        r = subprocess.run([br_backend, "-e", js], input=payload, capture_output=True)
        if r.returncode != 0:
            err = r.stderr.decode("utf-8", "replace").strip()
            sys.exit(f"brotli precompression failed via {br_backend}: {err}")
    elif br_backend == "py-brotli":
        import brotli  # type: ignore
        for p in targets:
            pathlib.Path(str(p) + ".br").write_bytes(brotli.compress(p.read_bytes(), quality=11))
    elif br_backend == "cli-brotli":
        for p in targets:
            r = subprocess.run(["brotli", "-q", "11", "-c"], input=p.read_bytes(), capture_output=True)
            if r.returncode != 0:
                err = r.stderr.decode("utf-8", "replace").strip()
                sys.exit(f"brotli precompression failed for {p}: {err}")
            pathlib.Path(str(p) + ".br").write_bytes(r.stdout)
    else:
        sys.exit(f"unsupported brotli backend: {br_backend}")
PY
}

# Writes `assets.json` (`schema: "rune-web-assets-v1"`) listing every runtime asset in `$next_dir`
# with deterministic size and SHA-256 digests for service-worker precaching and CDN warm-up.
write_assets_manifest() {
    local next_dir=$1 wasm_features_json=${2:-$DEFAULT_WASM_FEATURES_JSON}
    python3 - "$next_dir" "$wasm_features_json" <<'PY'
import hashlib, json, os, pathlib, re, sys

next_dir = pathlib.Path(sys.argv[1])
wasm_features = json.loads(sys.argv[2])
if not isinstance(wasm_features, list):
    sys.exit(f"expected JSON array for wasm features, got {type(wasm_features).__name__}")

SIDE_PATTERNS = [
    (re.compile(r"^highlights\.[0-9a-f]{12}\.wasm$"), "highlights.wasm", "side_module"),
    (re.compile(r"^mermaid\.[0-9a-f]{12}\.wasm$"), "mermaid.wasm", "side_module"),
    (re.compile(r"^spell\.[0-9a-f]{12}\.wasm$"), "spell.wasm", "side_module"),
    (re.compile(r"^math/ratex-math\.[0-9a-f]{12}\.wasm\.deflate$"), "math/ratex-math.wasm.deflate", "math"),
    (re.compile(r"^math/katex-fonts\.[0-9a-f]{12}\.pack\.deflate$"), "math/katex-fonts.pack.deflate", "math"),
]

split_chunk_files = set()
for mname in ("split-manifest.json", "split-manifest-webgl.json"):
    mp = next_dir / mname
    if mp.is_file():
        mdata = json.loads(mp.read_text(encoding="utf-8"))
        sh = mdata.get("shared")
        if isinstance(sh, dict) and sh.get("file"):
            split_chunk_files.add(sh["file"])
        for ch in mdata.get("chunks") or []:
            if isinstance(ch, dict) and ch.get("file"):
                split_chunk_files.add(ch["file"])

side_assets = {}
encodings_by_parent = {}
files = []
for dirpath, dirnames, filenames in os.walk(next_dir, followlinks=False):
    dirnames.sort()
    filenames.sort()
    for name in filenames:
        if name.startswith("."):
            continue
        p = pathlib.Path(dirpath) / name
        rel = p.relative_to(next_dir).as_posix()
        if rel in ("assets.json", "index.html", "reload.js", "sw.js") or rel.endswith(".d.ts"):
            continue
        if p.is_symlink():
            continue
        data = p.read_bytes()
        sha = hashlib.sha256(data).hexdigest()
        if rel.endswith(".br") or rel.endswith(".gz"):
            enc = rel[-2:]
            parent_rel = rel[:-3]
            if (next_dir / parent_rel).is_file():
                encodings_by_parent.setdefault(parent_rel, {})[enc] = {
                    "path": rel,
                    "bytes": len(data),
                    "sha256": sha,
                }
                continue
        logical = None
        kind = "asset"
        if rel in split_chunk_files:
            kind = "chunk"
        else:
            for rx, log_name, rx_kind in SIDE_PATTERNS:
                if rx.fullmatch(rel):
                    logical = log_name
                    kind = rx_kind
                    side_assets[log_name] = rel
                    break
            if logical is None:
                if rel in ("app.js", "app_bg.wasm", "app-webgl.js", "app-webgl_bg.wasm"):
                    kind = "entry"
                elif rel in ("loader.js", "chunk-loader.js"):
                    kind = "loader"
                elif rel in ("split-manifest.json", "split-manifest-webgl.json"):
                    kind = "manifest"
                elif rel.startswith("snippets/"):
                    kind = "snippet"
                elif rel.startswith("math/"):
                    kind = "math"
                elif rel.startswith("i18n/"):
                    kind = "i18n"
                elif rel.endswith(".ttf") or rel.endswith(".woff2"):
                    kind = "font"
        entry = {"path": rel, "kind": kind, "bytes": len(data), "sha256": sha}
        if logical is not None:
            entry["logical"] = logical
        files.append(entry)

for entry in files:
    encs = encodings_by_parent.get(entry["path"])
    if encs:
        entry["encodings"] = dict(sorted(encs.items()))

files.sort(key=lambda e: e["path"])
doc = {
    "schema": "rune-web-assets-v1",
    "wasm_features": wasm_features,
    "side_assets": dict(sorted(side_assets.items())),
    "files": files,
}
(next_dir / "assets.json").write_text(
    json.dumps(doc, indent=2) + "\n",
    encoding="utf-8",
    newline="\n",
)
PY
}

# Generates a precache service worker (`sw.js`) from `$next_dir/assets.json` and any split
# manifest (`split-manifest.json`, `split-manifest-webgl.json`). Precaches main entries, loaders,
# snippets, and manifests; caches split chunks and content-hashed side assets on fetch
# (cache-first); always revalidates `index.html`, navigations, and manifests (network-first with
# offline cache fallback); drops older `rune-web-*` caches on activate; and waits for a
# `SKIP_WAITING` message so `watchServiceWorkerUpdate` / `applyServiceWorkerUpdate` work unchanged.
write_service_worker() {
    local next_dir=$1 is_immutable=$2
    python3 - "$next_dir" "$is_immutable" <<'PY'
import hashlib, json, pathlib, sys

next_dir = pathlib.Path(sys.argv[1])
immutable = sys.argv[2] == "true"
assets_path = next_dir / "assets.json"
if not assets_path.is_file():
    sys.exit(f"missing {assets_path} while generating sw.js")
doc = json.loads(assets_path.read_text(encoding="utf-8"))
files = doc.get("files") or []

def entry_rel(path: str, sha256: str) -> str:
    h16 = sha256[:16]
    if immutable and "." in path and "/" not in path:
        stem, ext = path.rsplit(".", 1)
        return f"{stem}.{h16}.{ext}"
    return f"{path}?v={h16}"

precache_urls = []
precache_cache_first_urls = []
optional_precache_urls = ["./index.html", "./assets.json"]
revalidate_paths = {"", "index.html", "assets.json"}
cache_first_paths = set()

hasher = hashlib.sha256()
hasher.update(f"rune-sw-v1:immutable={int(immutable)}\n".encode("utf-8"))

for item in sorted(files, key=lambda e: e.get("path", "")):
    path = item.get("path")
    kind = item.get("kind")
    sha = item.get("sha256")
    if not isinstance(path, str) or not isinstance(sha, str):
        continue
    hasher.update(f"{path}\t{sha}\n".encode("utf-8"))
    if kind in ("entry", "loader"):
        rel_url = "./" + entry_rel(path, sha)
        precache_urls.append(rel_url)
        precache_cache_first_urls.append(rel_url)
        if immutable:
            cache_first_paths.add(entry_rel(path, sha))
    elif kind == "snippet":
        rel_url = "./" + path
        precache_urls.append(rel_url)
        precache_cache_first_urls.append(rel_url)
        cache_first_paths.add(path)
    elif kind == "manifest":
        rel_url = "./" + entry_rel(path, sha)
        precache_urls.append(rel_url)
        revalidate_paths.add(path)
        optional_precache_urls.append("./" + path)
        if immutable:
            revalidate_paths.add(entry_rel(path, sha))
    elif kind in ("chunk", "side_module", "math", "i18n", "font"):
        cache_first_paths.add(path)

for mname in ("split-manifest.json", "split-manifest-webgl.json"):
    mp = next_dir / mname
    if not mp.is_file():
        continue
    revalidate_paths.add(mname)
    mdata = json.loads(mp.read_text(encoding="utf-8"))
    sh = mdata.get("shared")
    if isinstance(sh, dict) and isinstance(sh.get("file"), str):
        cache_first_paths.add(sh["file"])
    for ch in mdata.get("chunks") or []:
        if isinstance(ch, dict) and isinstance(ch.get("file"), str):
            cache_first_paths.add(ch["file"])

version = hasher.hexdigest()[:16]
precache_urls = sorted(set(precache_urls))
precache_cache_first_urls = sorted(set(precache_cache_first_urls))
optional_precache_urls = sorted(set(optional_precache_urls) - set(precache_urls))
revalidate_list = sorted(revalidate_paths)
cache_first_list = sorted(cache_first_paths)

sw_src = f"""// Generated precache service worker for `scripts/web-build.sh --sw`.
// Do not edit by hand; regenerated on each `web-build.sh --sw` run.
'use strict';

const CACHE_PREFIX = 'rune-web-';
const BUILD_VERSION = {json.dumps(version)};
const CACHE_NAME = CACHE_PREFIX + BUILD_VERSION;
const PRECACHE_URLS = {json.dumps(precache_urls, indent=2)};
const PRECACHE_CACHE_FIRST_URLS = {json.dumps(precache_cache_first_urls, indent=2)};
const OPTIONAL_PRECACHE_URLS = {json.dumps(optional_precache_urls, indent=2)};
const REVALIDATE_PATHS = new Set({json.dumps(revalidate_list)});
const CACHE_FIRST_PATHS = new Set({json.dumps(cache_first_list)});

const SCOPE_URL = new URL(
    self.registration && self.registration.scope ? self.registration.scope : './',
    self.location.href,
);
const SCOPE_PATH = SCOPE_URL.pathname.endsWith('/') ? SCOPE_URL.pathname : SCOPE_URL.pathname + '/';
const ROOT_URL = new URL('./', SCOPE_URL).href;
const INDEX_URL = new URL('./index.html', SCOPE_URL).href;
const PRECACHE_EXACT = new Set(PRECACHE_CACHE_FIRST_URLS.map((rel) => new URL(rel, SCOPE_URL).href));

self.addEventListener('install', (event) => {{
    event.waitUntil((async () => {{
        const cache = await caches.open(CACHE_NAME);
        await Promise.all(PRECACHE_URLS.map(async (rel) => {{
            const url = new URL(rel, SCOPE_URL).href;
            const response = await fetch(url, {{ cache: 'reload' }});
            if (!response || !response.ok) {{
                throw new Error(`Failed to precache ${{rel}}: HTTP ${{response ? response.status : 0}}`);
            }}
            await cache.put(url, response);
        }}));
        await Promise.all(OPTIONAL_PRECACHE_URLS.map(async (rel) => {{
            const url = new URL(rel, SCOPE_URL).href;
            try {{
                const response = await fetch(url, {{ cache: 'reload' }});
                if (response && response.ok) {{
                    if (rel === './index.html') {{
                        await cache.put(ROOT_URL, response.clone());
                    }}
                    await cache.put(url, response);
                }}
            }} catch {{
                // Optional shell/manifest entry (for example index.html under --no-html).
            }}
        }}));
    }})());
}});

self.addEventListener('message', (event) => {{
    const data = event && event.data;
    if (data === 'SKIP_WAITING' || (data && typeof data === 'object' && data.type === 'SKIP_WAITING')) {{
        self.skipWaiting();
    }}
}});

self.addEventListener('activate', (event) => {{
    event.waitUntil((async () => {{
        const keys = await caches.keys();
        await Promise.all(
            keys
                .filter((key) => key.startsWith(CACHE_PREFIX) && key !== CACHE_NAME)
                .map((key) => caches.delete(key)),
        );
        if (self.clients && typeof self.clients.claim === 'function') {{
            await self.clients.claim();
        }}
    }})());
}});

async function networkFirst(request, isDocument) {{
    const cache = await caches.open(CACHE_NAME);
    try {{
        const response = isDocument
            ? await fetch(request.url, {{ cache: 'no-cache', credentials: 'same-origin' }})
            : await fetch(request, {{ cache: 'no-cache' }});
        if (response && response.ok) {{
            await cache.put(request, response.clone());
            if (isDocument) {{
                await cache.put(INDEX_URL, response.clone());
            }}
        }}
        return response;
    }} catch (error) {{
        const cached = await cache.match(request);
        if (cached) return cached;
        if (isDocument) {{
            const indexCached = (await cache.match(INDEX_URL)) || (await cache.match(ROOT_URL));
            if (indexCached) return indexCached;
        }}
        throw error;
    }}
}}

async function cacheFirst(request) {{
    const cache = await caches.open(CACHE_NAME);
    const cached = await cache.match(request);
    if (cached) return cached;
    const response = await fetch(request);
    if (response && response.ok) {{
        await cache.put(request, response.clone());
    }}
    return response;
}}

self.addEventListener('fetch', (event) => {{
    const request = event.request;
    if (!request || request.method !== 'GET') return;
    let url;
    try {{
        url = new URL(request.url);
    }} catch {{
        return;
    }}
    if (url.origin !== SCOPE_URL.origin || !url.pathname.startsWith(SCOPE_PATH)) return;
    const relPath = url.pathname.slice(SCOPE_PATH.length);
    if (relPath === 'sw.js') return;
    const isDocument = request.mode === 'navigate' || relPath === '' || relPath === 'index.html';
    if (isDocument || REVALIDATE_PATHS.has(relPath)) {{
        event.respondWith(networkFirst(request, isDocument));
        return;
    }}
    if (PRECACHE_EXACT.has(url.href) || CACHE_FIRST_PATHS.has(relPath)) {{
        event.respondWith(cacheFirst(request));
    }}
}});
"""

(next_dir / "sw.js").write_text(sw_src, encoding="utf-8", newline="\n")
PY
}

print_wasm_sizes() {
    if $dual_gpu && $split && [[ -f "$out/split-manifest.json" && -f "$out/split-manifest-webgl.json" ]]; then
        py_lf - "$out" "$out/split-manifest.json" "$out/split-manifest-webgl.json" <<'PY'
import gzip, json, pathlib, sys

out_dir = pathlib.Path(sys.argv[1])
for variant_label, man_arg in (("webgpu", sys.argv[2]), ("webgl", sys.argv[3])):
    manifest = json.loads(pathlib.Path(man_arg).read_text(encoding="utf-8"))
    entries = [("main", manifest.get("main") or {})]
    if isinstance(manifest.get("shared"), dict):
        entries.append((manifest["shared"].get("name", "shared"), manifest["shared"]))
    for chunk in manifest.get("chunks") or []:
        entries.append((chunk.get("name", chunk.get("file", "chunk")), chunk))
    for label, entry in entries:
        fname = entry.get("file")
        if not fname:
            continue
        p = out_dir / fname
        b = p.read_bytes()
        gz = len(gzip.compress(b, mtime=0))
        br = entry.get("brotli_bytes")
        br_s = f", {br:,} bytes brotli" if isinstance(br, int) else ""
        print(f"{variant_label:<7} {label:<12} {p}: {len(b):,} bytes raw, {gz:,} bytes gzip{br_s}")
PY
    elif $dual_gpu; then
        py_lf -c '
import gzip, pathlib, sys
wp, gp = pathlib.Path(sys.argv[1]), pathlib.Path(sys.argv[2])
wb, gb = wp.read_bytes(), gp.read_bytes()
wg, gg = len(gzip.compress(wb, mtime=0)), len(gzip.compress(gb, mtime=0))
print(f"webgpu  {wp}: {len(wb):,} bytes raw, {wg:,} bytes gzip")
print(f"webgl   {gp}: {len(gb):,} bytes raw, {gg:,} bytes gzip ({len(gb) - len(wb):+,} raw, {gg - wg:+,} gzip)")
' "$out/app_bg.wasm" "$out/app-webgl_bg.wasm"
    elif $split && [[ -f "$out/split-manifest.json" ]]; then
        py_lf - "$out" "$out/split-manifest.json" <<'PY'
import gzip, json, pathlib, sys

out_dir = pathlib.Path(sys.argv[1])
manifest = json.loads(pathlib.Path(sys.argv[2]).read_text(encoding="utf-8"))
entries = [("main", manifest.get("main") or {})]
if isinstance(manifest.get("shared"), dict):
    entries.append((manifest["shared"].get("name", "shared"), manifest["shared"]))
for chunk in manifest.get("chunks") or []:
    entries.append((chunk.get("name", chunk.get("file", "chunk")), chunk))
for label, entry in entries:
    fname = entry.get("file")
    if not fname:
        continue
    p = out_dir / fname
    b = p.read_bytes()
    gz = len(gzip.compress(b, mtime=0))
    br = entry.get("brotli_bytes")
    br_s = f", {br:,} bytes brotli" if isinstance(br, int) else ""
    print(f"{label:<12} {p}: {len(b):,} bytes raw, {gz:,} bytes gzip{br_s}")
PY
    else
        py_lf -c 'import gzip,pathlib,sys; p=pathlib.Path(sys.argv[1]); b=p.read_bytes(); print(f"{p}: {len(b):,} bytes raw, {len(gzip.compress(b,mtime=0)):,} bytes gzip")' "$out/app_bg.wasm"
    fi
}

resolved_webgl_feature=
if $dual_gpu; then
    echo "note: --dual-gpu is deprecated (the WebGL2 GPU renderer was retired; rune/webgl is a no-op alias). Drop --dual-gpu to ship a single build (or --split alone) with automatic CpuPainter fallback." >&2
    resolved_webgl_feature=$(resolve_webgl_feature)
    validate_dual_gpu_features "$resolved_webgl_feature" ${features[@]+"${features[@]}"}
fi

# `rune-mermaid` executes diagram parsing, layout, and SVG export inside a lazily-fetched
# `mermaid.wasm` module on `wasm32-unknown-unknown` beside `app.js`. Locate `rune-mermaid` via
# the build's dep-info (`src/wasm_host.rs` is compiled iff `rune-mermaid` is linked for
# `wasm32-unknown-unknown`) or via `cargo metadata` for git/registry dependencies, then copy a
# prebuilt module (`$MERMAID_WASM` or `assets/mermaid.wasm`) or compile `tools/mermaid-wasm`.
copy_mermaid_wasm() {
    local dep=$1 dest=$2 run_opt=${3:-$opt} mm_dir= has_dep=0 need_meta=1 full_meta= guest_manifest= built=
    if [[ -f $dep ]]; then
        has_dep=1
        mm_dir=$(awk '
            {
                gsub(/\r$/, "")
                gsub(/\\ /, "\034")
                gsub(/\\/, "/")
                n = split($0, a, /[ \t]+/)
                for (i = 1; i <= n; i++) {
                    gsub(/\034/, " ", a[i])
                    sub(/:$/, "", a[i])
                    if (a[i] ~ /(^|\/)rune-mermaid\/src\/wasm_host\.rs$/ || a[i] == "src/wasm_host.rs") {
                        if (a[i] == "src/wasm_host.rs") {
                            print "."
                        } else {
                            sub(/\/src\/wasm_host\.rs$/, "", a[i])
                            print a[i]
                        }
                        exit
                    }
                }
            }
        ' "$dep") || return 1
        mm_dir=${mm_dir%$'\r'}
    fi
    if [[ -z $mm_dir && $has_dep == 1 && -f "${root:-}/Cargo.lock" ]]; then
        need_meta=$(py_lf -c '
import sys, tomllib
pkgs = tomllib.load(open(sys.argv[1], "rb")).get("package", [])
print("1" if any(p.get("name") == "rune-mermaid" and p.get("source") for p in pkgs) else "0")
' "$root/Cargo.lock") || return 1
        need_meta=${need_meta%$'\r'}
    fi
    if [[ -z $mm_dir && $need_meta == 1 ]]; then
        if ! full_meta=$("$cargo" metadata --format-version 1 --offline --filter-platform wasm32-unknown-unknown 2>/dev/null); then
            if ! full_meta=$("$cargo" metadata --format-version 1 --filter-platform wasm32-unknown-unknown); then
                echo "failed to locate Rune mermaid.wasm: cargo metadata failed" >&2
                return 1
            fi
        fi
        mm_dir=$(py_lf -c '
import json, sys
m = json.load(sys.stdin)
pkg_name, kind, has_dep = sys.argv[1], sys.argv[2], sys.argv[3] == "1"
pkgs = {p["id"]: p for p in m["packages"]}
members = set(m.get("workspace_members", []))
root = next((p["id"] for p in m["packages"] if p["id"] in members and p["name"] == pkg_name), None)
if root is None:
    root = next((p["id"] for p in m["packages"] if p["name"] == pkg_name), None)
if root is None:
    sys.exit(f"failed to locate Rune mermaid.wasm: package {pkg_name!r} not in cargo metadata")
resolve = m.get("resolve") or {}
nodes = {n["id"]: n for n in resolve.get("nodes", [])}
if root not in nodes:
    sys.exit(f"failed to locate Rune mermaid.wasm: package {pkg_name!r} missing from resolve graph")
seen, todo, mms = {root}, [root], []
while todo:
    cur = todo.pop()
    node = nodes.get(cur)
    if node is None:
        continue
    if pkgs[cur]["name"] == "rune-mermaid":
        mms.append(pkgs[cur])
    allow_dev = cur == root and kind == "example"
    for dep in node.get("deps", []):
        kinds = dep.get("dep_kinds") or [{"kind": None}]
        if not any(dk.get("kind") is None or (allow_dev and dk.get("kind") == "dev") for dk in kinds):
            continue
        pid = dep["pkg"]
        if pid not in seen and pid in pkgs:
            seen.add(pid)
            todo.append(pid)
found = [p for p in mms if not (has_dep and p.get("source") is None)]
if not found:
    sys.exit(0)
dirs = set()
for p in found:
    parts = p["manifest_path"].replace("\\", "/").rsplit("/", 1)
    dirs.add(parts[0] if len(parts) == 2 else ".")
if len(dirs) != 1:
    sys.exit("failed to locate Rune mermaid.wasm: multiple rune-mermaid packages found")
sys.stdout.write(next(iter(dirs)))
' "$package" "$kind" "$has_dep" <<< "$full_meta") || return 1
        mm_dir=${mm_dir%$'\r'}
    fi
    if [[ -n $mm_dir ]]; then
        if [[ $mm_dir != /* && $mm_dir != [A-Za-z]:/* && -n ${root:-} && -d "$root/$mm_dir" ]]; then
            mm_dir="$root/$mm_dir"
        fi
        if [[ -n ${MERMAID_WASM:-} && -f "$MERMAID_WASM" ]]; then
            cp "$MERMAID_WASM" "$dest/mermaid.wasm" || return 1
            return 0
        fi
        if [[ -f "$mm_dir/assets/mermaid.wasm" ]]; then
            cp "$mm_dir/assets/mermaid.wasm" "$dest/mermaid.wasm" || return 1
            return 0
        fi
        guest_manifest="$mm_dir/../../tools/mermaid-wasm/Cargo.toml"
        if [[ ! -f "$guest_manifest" ]]; then
            echo "missing Rune mermaid guest crate: $guest_manifest (or set MERMAID_WASM)" >&2
            return 1
        fi
        local rune_root guest_target="$target/mermaid-wasm"
        rune_root=$(cd "$mm_dir/../.." && pwd) || return 1
        CARGO_PROFILE_RELEASE_OPT_LEVEL=z \
        CARGO_PROFILE_RELEASE_LTO=true \
        CARGO_PROFILE_RELEASE_CODEGEN_UNITS=1 \
        CARGO_PROFILE_RELEASE_DEBUG=0 \
        CARGO_PROFILE_RELEASE_STRIP=true \
        RUSTFLAGS="${RUSTFLAGS:-} --remap-path-prefix=$rune_root=/rune -C link-arg=--max-memory=67108864" \
        "$cargo" build --locked --release --target wasm32-unknown-unknown \
            --manifest-path "$guest_manifest" \
            --target-dir "$guest_target" || return 1
        built="$guest_target/wasm32-unknown-unknown/release/mermaid_wasm.wasm"
        if [[ ! -f "$built" ]]; then
            echo "missing compiled Rune mermaid module: $built" >&2
            return 1
        fi
        cp "$built" "$dest/mermaid.wasm" || return 1
        if $run_opt; then
            optimize_wasm_file "$dest/mermaid.wasm" "$names" false true || return 1
        fi
    fi
}

# `rune-spell` executes Hunspell (`spellbook`) dictionary checks and suggestions inside a
# lazily-fetched `spell.wasm` module on `wasm32-unknown-unknown` beside `app.js` when the
# `hunspell` feature is enabled. Locate `rune-spell` via the build's dep-info (`src/wasm_host.rs`
# is compiled iff `rune-spell/hunspell` is linked for `wasm32-unknown-unknown`) or via
# `cargo metadata` for git/registry dependencies, then copy a prebuilt module (`$SPELL_WASM` or
# `assets/spell.wasm`) or compile `tools/spell-wasm`.
copy_spell_wasm() {
    local dep=$1 dest=$2 run_opt=${3:-$opt} sp_dir= has_dep=0 need_meta=1 full_meta= guest_manifest= built=
    if [[ -f $dep ]]; then
        has_dep=1
        sp_dir=$(awk -v pkg="$package" '
            {
                gsub(/\r$/, "")
                gsub(/\\ /, "\034")
                gsub(/\\/, "/")
                n = split($0, a, /[ \t]+/)
                for (i = 1; i <= n; i++) {
                    gsub(/\034/, " ", a[i])
                    sub(/:$/, "", a[i])
                    if (a[i] ~ /(^|\/)rune-spell\/src\/wasm_host\.rs$/ || (pkg == "rune-spell" && a[i] == "src/wasm_host.rs")) {
                        if (a[i] == "src/wasm_host.rs") {
                            print "."
                        } else {
                            sub(/\/src\/wasm_host\.rs$/, "", a[i])
                            print a[i]
                        }
                        exit
                    }
                }
            }
        ' "$dep") || return 1
        sp_dir=${sp_dir%$'\r'}
    fi
    if [[ -z $sp_dir && $has_dep == 1 && -f "${root:-}/Cargo.lock" ]]; then
        need_meta=$(py_lf -c '
import sys, tomllib
pkgs = tomllib.load(open(sys.argv[1], "rb")).get("package", [])
print("1" if any(p.get("name") == "rune-spell" and p.get("source") for p in pkgs) else "0")
' "$root/Cargo.lock") || return 1
        need_meta=${need_meta%$'\r'}
    fi
    if [[ -z $sp_dir && $need_meta == 1 ]]; then
        local meta_args=(--format-version 1 --filter-platform wasm32-unknown-unknown)
        if (( ${#features[@]} )); then
            local pkg_manifest
            pkg_manifest=$(py_lf -c '
import json, sys
m = json.load(sys.stdin)
p = next((p for p in m["packages"] if p["name"] == sys.argv[1]), None)
if p is not None and p.get("manifest_path"):
    sys.stdout.write(p["manifest_path"])
' "$package" <<< "$meta") || return 1
            pkg_manifest=${pkg_manifest%$'\r'}
            [[ -n $pkg_manifest ]] && meta_args+=(--manifest-path "$pkg_manifest")
            meta_args+=("${features[@]}")
        fi
        if ! full_meta=$("$cargo" metadata "${meta_args[@]}" --offline 2>/dev/null); then
            if ! full_meta=$("$cargo" metadata "${meta_args[@]}"); then
                echo "failed to locate Rune spell.wasm: cargo metadata failed" >&2
                return 1
            fi
        fi
        sp_dir=$(py_lf -c '
import json, sys
m = json.load(sys.stdin)
pkg_name, kind, has_dep = sys.argv[1], sys.argv[2], sys.argv[3] == "1"
pkgs = {p["id"]: p for p in m["packages"]}
members = set(m.get("workspace_members", []))
root = next((p["id"] for p in m["packages"] if p["id"] in members and p["name"] == pkg_name), None)
if root is None:
    root = next((p["id"] for p in m["packages"] if p["name"] == pkg_name), None)
if root is None:
    sys.exit(f"failed to locate Rune spell.wasm: package {pkg_name!r} not in cargo metadata")
resolve = m.get("resolve") or {}
nodes = {n["id"]: n for n in resolve.get("nodes", [])}
if root not in nodes:
    sys.exit(f"failed to locate Rune spell.wasm: package {pkg_name!r} missing from resolve graph")
seen, todo, sps = {root}, [root], []
while todo:
    cur = todo.pop()
    node = nodes.get(cur)
    if node is None:
        continue
    if pkgs[cur]["name"] == "rune-spell":
        sps.append((pkgs[cur], node))
    allow_dev = cur == root and kind == "example"
    for dep in node.get("deps", []):
        kinds = dep.get("dep_kinds") or [{"kind": None}]
        if not any(dk.get("kind") is None or (allow_dev and dk.get("kind") == "dev") for dk in kinds):
            continue
        pid = dep["pkg"]
        if pid not in seen and pid in pkgs:
            seen.add(pid)
            todo.append(pid)
found = [p for p, n in sps if "hunspell" in n.get("features", []) and not (has_dep and p.get("source") is None)]
if not found:
    sys.exit(0)
dirs = set()
for p in found:
    parts = p["manifest_path"].replace("\\", "/").rsplit("/", 1)
    dirs.add(parts[0] if len(parts) == 2 else ".")
if len(dirs) != 1:
    sys.exit("failed to locate Rune spell.wasm: multiple rune-spell packages with hunspell found")
sys.stdout.write(next(iter(dirs)))
' "$package" "$kind" "$has_dep" <<< "$full_meta") || return 1
        sp_dir=${sp_dir%$'\r'}
    fi
    if [[ -n $sp_dir ]]; then
        if [[ $sp_dir != /* && $sp_dir != [A-Za-z]:/* && -n ${root:-} && -d "$root/$sp_dir" ]]; then
            sp_dir="$root/$sp_dir"
        fi
        if [[ -n ${SPELL_WASM:-} && -f "$SPELL_WASM" ]]; then
            cp "$SPELL_WASM" "$dest/spell.wasm" || return 1
            return 0
        fi
        if [[ -f "$sp_dir/assets/spell.wasm" ]]; then
            cp "$sp_dir/assets/spell.wasm" "$dest/spell.wasm" || return 1
            return 0
        fi
        guest_manifest="$sp_dir/../../tools/spell-wasm/Cargo.toml"
        if [[ ! -f "$guest_manifest" ]]; then
            echo "missing Rune spell guest crate: $guest_manifest (or set SPELL_WASM)" >&2
            return 1
        fi
        local rune_root guest_target="$target/spell-wasm"
        rune_root=$(cd "$sp_dir/../.." && pwd) || return 1
        CARGO_PROFILE_RELEASE_OPT_LEVEL=z \
        CARGO_PROFILE_RELEASE_LTO=true \
        CARGO_PROFILE_RELEASE_CODEGEN_UNITS=1 \
        CARGO_PROFILE_RELEASE_DEBUG=0 \
        CARGO_PROFILE_RELEASE_STRIP=true \
        RUSTFLAGS="${RUSTFLAGS:-} --remap-path-prefix=$rune_root=/rune -C link-arg=--max-memory=268435456" \
        "$cargo" build --locked --release --target wasm32-unknown-unknown \
            --manifest-path "$guest_manifest" \
            --target-dir "$guest_target" || return 1
        built="$guest_target/wasm32-unknown-unknown/release/spell_wasm.wasm"
        if [[ ! -f "$built" ]]; then
            echo "missing compiled Rune spell module: $built" >&2
            return 1
        fi
        cp "$built" "$dest/spell.wasm" || return 1
        if $run_opt; then
            optimize_wasm_file "$dest/spell.wasm" "$names" false true || return 1
        fi
    fi
}

# Stages deferred `rune-i18n` locale blobs (`i18n/<id>.<hash16>.{txt,spans}`) from Cargo build
# script `OUT_DIR/i18n/manifest.json` outputs discovered in the build's dep-info. Embedded locales
# (`"embedded": true`) are skipped, every staged filename and 16-hex SHA-256 digest is verified
# fail-closed, and symlinks or path traversal entries are rejected.
copy_i18n_blobs() {
    local dep=$1 dest=$2
    [[ -f $dep ]] || return 0
    python3 - "$dep" "$dest" "${root:-}" <<'PY'
import hashlib, json, os, pathlib, re, sys

dep_path = pathlib.Path(sys.argv[1])
dest_dir = pathlib.Path(sys.argv[2])
root_dir = sys.argv[3]

OUT_DIR_PREFIX = r"(?:.+/)?build/[^/]+/out"
BLOB_REF_RE = re.compile(rf"^{OUT_DIR_PREFIX}/(?:.+/)?i18n/[^/]+\.(?:txt|spans)$")
MANIFEST_REF_RE = re.compile(rf"^{OUT_DIR_PREFIX}/(?:.+/)?i18n/manifest\.json$")
RS_REF_RE = re.compile(rf"^{OUT_DIR_PREFIX}/i18n\.rs$")
LOCALE_ID_RE = re.compile(r"^[A-Za-z0-9_-]+$")
SHA16_RE = re.compile(r"^[0-9a-f]{16}$")
HASHED_NAME_RE = re.compile(r"^[A-Za-z0-9_-]+\.[0-9a-f]{16}\.(?:txt|spans)$")
SRC_NAME_RE = re.compile(r"^[A-Za-z0-9_-]+\.(?:txt|spans)$")

candidate_dirs = []
seen_raw = set()

for raw_line in dep_path.read_text(encoding="utf-8", errors="surrogateescape").splitlines():
    line = raw_line.rstrip("\r")
    # Match `copy_inter_faces`: preserve Make-escaped spaces before normalizing Windows slashes.
    line = line.replace("\\ ", "\x1c").replace("\\", "/")
    for tok in re.split(r"[ \t]+", line):
        if not tok:
            continue
        tok = tok.replace("\x1c", " ")
        if tok.endswith(":"):
            tok = tok[:-1]
        if BLOB_REF_RE.fullmatch(tok) or MANIFEST_REF_RE.fullmatch(tok):
            cand = tok.rsplit("/", 1)[0]
        elif RS_REF_RE.fullmatch(tok):
            cand = tok[:-3]
        else:
            continue
        if cand not in seen_raw:
            seen_raw.add(cand)
            candidate_dirs.append(cand)

seen_real = set()
out_i18n = dest_dir / "i18n"

for raw_dir in candidate_dirs:
    p = pathlib.Path(raw_dir)
    if not p.is_absolute() and root_dir:
        candidate_under_root = pathlib.Path(root_dir) / p
        if candidate_under_root.exists() or candidate_under_root.is_symlink():
            p = candidate_under_root
    if p.is_symlink():
        if (p / "manifest.json").exists() or (p / "manifest.json").is_symlink():
            sys.exit(f"refusing symlink i18n directory: {p}")
        continue
    if not p.is_dir():
        continue
    manifest_path = p / "manifest.json"
    if manifest_path.is_symlink():
        sys.exit(f"refusing symlink in i18n manifest: {manifest_path}")
    if not manifest_path.exists():
        continue
    if not manifest_path.is_file():
        sys.exit(f"invalid i18n manifest (not a regular file): {manifest_path}")

    real_dir = os.path.realpath(str(p))
    if real_dir in seen_real:
        continue
    seen_real.add(real_dir)

    try:
        doc = json.loads(manifest_path.read_text(encoding="utf-8"))
    except (OSError, UnicodeDecodeError, json.JSONDecodeError) as exc:
        sys.exit(f"invalid i18n manifest {manifest_path}: {exc}")

    if not isinstance(doc, dict) or type(doc.get("version")) is not int or doc.get("version") != 1:
        sys.exit(f"unsupported i18n manifest version in {manifest_path}")
    locales = doc.get("locales")
    if not isinstance(locales, list):
        sys.exit(f"invalid i18n manifest locales list in {manifest_path}")

    for entry in locales:
        if not isinstance(entry, dict):
            sys.exit(f"invalid i18n locale entry in {manifest_path}")
        embedded = entry.get("embedded")
        if not isinstance(embedded, bool):
            sys.exit(f"invalid i18n locale embedded flag in {manifest_path}")
        if embedded:
            continue

        locale_id = entry.get("id")
        if not isinstance(locale_id, str) or not LOCALE_ID_RE.fullmatch(locale_id):
            sys.exit(f"invalid i18n locale id {locale_id!r} in {manifest_path}")

        for field, ext in (("txt", "txt"), ("spans", "spans")):
            blob = entry.get(field)
            if not isinstance(blob, dict):
                sys.exit(f"missing i18n {field!r} object for locale {locale_id!r} in {manifest_path}")

            src_name = blob.get("file")
            if (
                not isinstance(src_name, str)
                or "/" in src_name
                or "\\" in src_name
                or ".." in src_name
                or not SRC_NAME_RE.fullmatch(src_name)
                or src_name != f"{locale_id}.{ext}"
            ):
                sys.exit(f"unsafe i18n source filename {src_name!r} in {manifest_path}")

            sha16 = blob.get("sha256_16")
            if not isinstance(sha16, str) or not SHA16_RE.fullmatch(sha16):
                sys.exit(f"invalid i18n sha256_16 {sha16!r} for {src_name!r} in {manifest_path}")

            asset_rel = blob.get("asset")
            if (
                not isinstance(asset_rel, str)
                or "\\" in asset_rel
                or ".." in asset_rel
                or not asset_rel.startswith("i18n/")
            ):
                sys.exit(f"unsafe i18n asset path {asset_rel!r} in {manifest_path}")
            hashed_name = asset_rel[len("i18n/"):]
            if (
                "/" in hashed_name
                or "\\" in hashed_name
                or ".." in hashed_name
                or not HASHED_NAME_RE.fullmatch(hashed_name)
                or hashed_name != f"{locale_id}.{sha16}.{ext}"
            ):
                sys.exit(f"unsafe i18n hashed filename {hashed_name!r} in {manifest_path}")

            src_path = p / src_name
            if src_path.is_symlink():
                sys.exit(f"refusing symlink in i18n blob: {src_path}")
            if not src_path.is_file():
                sys.exit(f"missing i18n blob file: {src_path}")
            if os.path.realpath(str(src_path.parent)) != real_dir:
                sys.exit(f"i18n blob escapes manifest directory: {src_path}")

            data = src_path.read_bytes()
            actual_sha16 = hashlib.sha256(data).hexdigest()[:16]
            if actual_sha16 != sha16:
                sys.exit(
                    f"i18n blob digest mismatch for {src_path}: "
                    f"expected {sha16}, got {actual_sha16}"
                )

            out_i18n.mkdir(parents=True, exist_ok=True)
            dst_path = out_i18n / hashed_name
            if dst_path.exists():
                if dst_path.is_symlink() or dst_path.read_bytes() != data:
                    sys.exit(f"conflicting i18n blob target: {dst_path}")
            else:
                dst_path.write_bytes(data)
PY
}

# Publishes staged files from `$next` into `$out` non-destructively (installing each file
# individually without `rm -rf` on shared directories such as `math/`, `snippets/`, or `i18n/`), records
# sorted relative POSIX file paths in `.rune-web-build-manifest`, prunes only exact stale file
# paths from the previous manifest, and removes now-empty subdirectories bottom-up with `rmdir`.
publish_staged_output() {
    local next_dir=$1 out_dir=$2 split_active=${3:-false} keep_n=${4:-0} keep_rel=${5:-0}
    python3 - "$next_dir" "$out_dir" "$split_active" "$keep_n" "$keep_rel" <<'PY'
import json, os, pathlib, re, sys

next_dir = pathlib.Path(sys.argv[1])
out_dir = pathlib.Path(sys.argv[2])
split_active = sys.argv[3] == "true"
keep_n = int(sys.argv[4]) if split_active else 0
keep_rel = int(sys.argv[5])
manifest_name = ".rune-web-build-manifest"
history_name = ".rune-web-chunk-history.json"
release_history_name = ".rune-web-release-history.json"
prev_manifest = out_dir / manifest_name
next_manifest = next_dir / manifest_name
history_path = out_dir / history_name
release_history_path = out_dir / release_history_name

MANAGED_FILES = {
    "app.js",
    "app.d.ts",
    "app_bg.wasm",
    "app_bg.wasm.d.ts",
    "app-webgl.js",
    "app-webgl.d.ts",
    "app-webgl_bg.wasm",
    "app-webgl_bg.wasm.d.ts",
    "loader.js",
    "chunk-loader.js",
    "split-manifest.json",
    "split-manifest-webgl.json",
    "assets.json",
    "sw.js",
    "Inter-Regular.ttf",
    "Inter-Medium.ttf",
    "Inter-SemiBold.ttf",
    "highlights.wasm",
    "mermaid.wasm",
    "spell.wasm",
}
MANAGED_DIRS = {"snippets", "math", "i18n"}
SPLIT_CHUNK_RE = re.compile(r"^[a-z0-9][a-z0-9_-]*(?:\.[a-z0-9][a-z0-9_-]*)?\.[0-9a-f]{12}\.wasm$")
SIDE_WASM_RE = re.compile(r"^(?:highlights|mermaid|spell)\.[0-9a-f]{12}\.wasm$")
HASHED_ENTRY_RE = re.compile(
    r"^(?:app|app-webgl|loader|chunk-loader)\.[0-9a-f]{16}\.js$"
    r"|^(?:app_bg|app-webgl_bg)\.[0-9a-f]{16}\.wasm$"
    r"|^(?:split-manifest|split-manifest-webgl)\.[0-9a-f]{16}\.json$"
)


def strip_encoding_suffix(rel: str) -> str:
    if rel.endswith(".br") or rel.endswith(".gz"):
        return rel[:-3]
    return rel


def is_immutable_release_asset(rel: str) -> bool:
    base = strip_encoding_suffix(rel)
    if base != rel and (base.endswith(".br") or base.endswith(".gz")):
        return False
    if "/" in base:
        return base.split("/", 1)[0] in MANAGED_DIRS
    return (
        HASHED_ENTRY_RE.fullmatch(base) is not None
        or SPLIT_CHUNK_RE.fullmatch(base) is not None
        or SIDE_WASM_RE.fullmatch(base) is not None
    )


def is_allowed_manifest_path(rel: str) -> bool:
    if not rel or rel.startswith("/") or "\\" in rel:
        return False
    parts = rel.split("/")
    if any(p in ("", ".", "..") or ":" in p for p in parts):
        return False
    if rel in (manifest_name, history_name, release_history_name, "index.html"):
        return False
    base = strip_encoding_suffix(rel)
    if base != rel and (base.endswith(".br") or base.endswith(".gz")):
        return False
    base_parts = base.split("/")
    if len(base_parts) == 1:
        return (
            base_parts[0] in MANAGED_FILES
            or SPLIT_CHUNK_RE.fullmatch(base_parts[0]) is not None
            or HASHED_ENTRY_RE.fullmatch(base_parts[0]) is not None
        )
    return base_parts[0] in MANAGED_DIRS


def read_split_chunks_from_dir(d: pathlib.Path) -> list[str]:
    found = set()
    for mname in ("split-manifest.json", "split-manifest-webgl.json"):
        mp = d / mname
        if not mp.is_file():
            continue
        try:
            data = json.loads(mp.read_text(encoding="utf-8"))
        except (OSError, json.JSONDecodeError):
            continue
        sh = data.get("shared")
        if isinstance(sh, dict) and isinstance(sh.get("file"), str) and SPLIT_CHUNK_RE.fullmatch(sh["file"]):
            found.add(sh["file"])
        for ch in data.get("chunks") or []:
            if isinstance(ch, dict) and isinstance(ch.get("file"), str) and SPLIT_CHUNK_RE.fullmatch(ch["file"]):
                found.add(ch["file"])
    return sorted(found)


new_files = []
for dirpath, dirnames, filenames in os.walk(next_dir, followlinks=False):
    dirnames.sort()
    filenames.sort()
    for name in filenames:
        p = pathlib.Path(dirpath) / name
        rel = p.relative_to(next_dir).as_posix()
        if rel in (manifest_name, history_name, release_history_name, "index.html"):
            continue
        if p.is_symlink():
            sys.exit(f"refusing symlink in staged web build output: {rel}")
        new_files.append(rel)

new_files.sort()
new_set = set(new_files)

prev_entries = set()
if prev_manifest.is_file():
    for raw in prev_manifest.read_text(encoding="utf-8").splitlines():
        rel = raw.rstrip("\r")
        if is_allowed_manifest_path(rel):
            prev_entries.add(rel)

for guarded_name, marker_text, label in (
    ("loader.js", "// Runtime GPU variant loader for `scripts/web-build.sh --dual-gpu`.", "Rune web-loader marker"),
    ("chunk-loader.js", "// Runtime split-chunk loader for `scripts/web-build.sh --split`.", "Rune chunk-loader marker"),
    ("assets.json", '"rune-web-assets-v1"', "Rune assets manifest schema"),
    ("sw.js", "// Generated precache service worker for `scripts/web-build.sh --sw`.", "Rune service worker marker"),
):
    if guarded_name in new_set and guarded_name not in prev_entries:
        existing_file = out_dir / guarded_name
        if existing_file.exists() or existing_file.is_symlink():
            is_rune_file = False
            if existing_file.is_file() and not existing_file.is_symlink():
                try:
                    existing_text = existing_file.read_text(encoding="utf-8")
                except (OSError, UnicodeDecodeError):
                    existing_text = ""
                is_rune_file = marker_text in existing_text
            if not is_rune_file:
                sys.exit(
                    f"refusing to overwrite existing custom {existing_file}: "
                    f"not tracked in .rune-web-build-manifest and missing {label}"
                )

retained_set = set()
updated_history = None
if keep_n > 0:
    current_chunks = read_split_chunks_from_dir(next_dir)
    prev_current = []
    prev_retained = []
    if history_path.is_file():
        try:
            hist = json.loads(history_path.read_text(encoding="utf-8"))
            if isinstance(hist, dict):
                prev_current = [f for f in (hist.get("current") or []) if isinstance(f, str) and SPLIT_CHUNK_RE.fullmatch(f)]
                for gen in hist.get("retained") or []:
                    if isinstance(gen, list):
                        prev_retained.append([f for f in gen if isinstance(f, str) and SPLIT_CHUNK_RE.fullmatch(f)])
        except (OSError, json.JSONDecodeError):
            pass
    if not prev_current:
        prev_current = read_split_chunks_from_dir(out_dir)
        if not prev_current:
            prev_current = sorted(
                rel for rel in prev_entries
                if SPLIT_CHUNK_RE.fullmatch(rel) and not SIDE_WASM_RE.fullmatch(rel)
            )
    retained_gens = list(prev_retained)
    if prev_current and set(prev_current) != set(current_chunks):
        retained_gens.insert(0, prev_current)
    retained_gens = retained_gens[:keep_n]
    cleaned_gens = []
    for gen in retained_gens:
        live = [f for f in gen if f in prev_entries and (out_dir / f).is_file()]
        if live:
            cleaned_gens.append(live)
            for f in live:
                if f not in new_set:
                    retained_set.add(f)
                    for enc in (".br", ".gz"):
                        sib = f + enc
                        if sib not in new_set and sib in prev_entries and (out_dir / sib).is_file():
                            retained_set.add(sib)
    updated_history = {"current": current_chunks, "retained": cleaned_gens}

updated_release_history = None
if keep_rel > 0:
    current_rel_assets = sorted(rel for rel in new_files if is_immutable_release_asset(rel))
    prev_rel_current = []
    prev_rel_retained = []
    if release_history_path.is_file():
        try:
            rhist = json.loads(release_history_path.read_text(encoding="utf-8"))
            if isinstance(rhist, dict):
                prev_rel_current = [
                    f for f in (rhist.get("current") or [])
                    if isinstance(f, str) and is_allowed_manifest_path(f) and is_immutable_release_asset(f)
                ]
                for gen in rhist.get("retained") or []:
                    if isinstance(gen, list):
                        prev_rel_retained.append([
                            f for f in gen
                            if isinstance(f, str) and is_allowed_manifest_path(f) and is_immutable_release_asset(f)
                        ])
        except (OSError, json.JSONDecodeError):
            pass
    if not prev_rel_current:
        prev_rel_current = sorted(rel for rel in prev_entries if is_immutable_release_asset(rel))
    rel_gens = list(prev_rel_retained)
    if prev_rel_current and set(prev_rel_current) != set(current_rel_assets):
        rel_gens.insert(0, prev_rel_current)
    rel_gens = rel_gens[:keep_rel]
    cleaned_rel_gens = []
    for gen in rel_gens:
        live = [f for f in gen if f in prev_entries and (out_dir / f).is_file()]
        if live:
            cleaned_rel_gens.append(live)
            retained_set.update(f for f in live if f not in new_set)
    updated_release_history = {"current": current_rel_assets, "retained": cleaned_rel_gens}

to_prune = [rel for rel in sorted(prev_entries) if rel not in new_set and rel not in retained_set]

if any(rel.startswith("i18n/") for rel in new_files) or any(rel.startswith("i18n/") for rel in to_prune):
    out_i18n = out_dir / "i18n"
    if out_i18n.is_symlink():
        sys.exit(f"refusing symlinked i18n output directory: {out_i18n}")
    if out_i18n.exists() and not out_i18n.is_dir():
        sys.exit(f"refusing non-directory i18n output path: {out_i18n}")

for rel in new_files:
    if not rel.startswith("i18n/"):
        continue
    dst = out_dir / rel
    if rel not in prev_entries and (dst.exists() or dst.is_symlink()):
        sys.exit(
            f"refusing to overwrite untracked existing file {dst}: "
            f"not tracked in .rune-web-build-manifest"
        )

tracked_files = sorted(new_set | retained_set)
next_manifest.write_text("".join(f"{rel}\n" for rel in tracked_files), encoding="utf-8", newline="\n")

for rel in new_files:
    src = next_dir / rel
    dst = out_dir / rel
    dst.parent.mkdir(parents=True, exist_ok=True)
    os.replace(src, dst)

for rel in to_prune:
    target = out_dir / rel
    if target.is_file() or target.is_symlink():
        target.unlink()
    parent = target.parent
    while parent != out_dir:
        try:
            parent.rmdir()
        except OSError:
            break
        parent = parent.parent

os.replace(next_manifest, prev_manifest)
if updated_history is not None:
    history_path.write_text(json.dumps(updated_history, indent=2) + "\n", encoding="utf-8", newline="\n")
elif history_path.is_file() or history_path.is_symlink():
    history_path.unlink()
if updated_release_history is not None:
    release_history_path.write_text(json.dumps(updated_release_history, indent=2) + "\n", encoding="utf-8", newline="\n")
elif release_history_path.is_file() or release_history_path.is_symlink():
    release_history_path.unlink()

for dirpath, _, _ in os.walk(next_dir, topdown=False, followlinks=False):
    pathlib.Path(dirpath).rmdir()
PY
}

build_once() {
    local start=$SECONDS
    # Build into a staging folder beside the output, then rename each file into place, so a
    # page loading mid-build never gets app.js and app_bg.wasm from different builds.
    local next="$out/.next"
    rm -rf "$next" || return 1
    mkdir -p "$next" || return 1
    local run_wasm_opt=false
    if [[ -n $opt_by ]]; then
        if ! command -v wasm-opt >/dev/null 2>&1; then
            echo "wasm-opt not found on PATH; --opt-by $opt_by requires binaryen's wasm-opt" >&2
            return 1
        fi
        run_wasm_opt=true
    elif $opt_level_explicit; then
        if [[ $opt_level != none ]]; then
            if ! command -v wasm-opt >/dev/null 2>&1; then
                echo "wasm-opt not found on PATH; --opt-level $opt_level requires binaryen's wasm-opt" >&2
                return 1
            fi
            run_wasm_opt=true
        fi
    elif $opt; then
        run_wasm_opt=true
    elif $size || ($split && ! $dev && ! $split_fast && ! $split_instrument); then
        if command -v wasm-opt >/dev/null 2>&1; then
            run_wasm_opt=true
        else
            echo "note: wasm-opt not found; skipping -Oz pass (install binaryen for smaller output)" >&2
        fi
    fi
    local run_esbuild=false
    if $size || ($split && ! $dev && ! $split_fast && ! $split_instrument); then
        if command -v esbuild >/dev/null 2>&1; then
            run_esbuild=true
        else
            echo "note: esbuild not found; skipping JS minification (install esbuild for smaller output)" >&2
        fi
    fi
    local report_named=""
    local build_wasm_features="$DEFAULT_WASM_FEATURES_JSON"
    if $size_report && ! ($dev || $names); then
        report_named="$out/.wasm-size-report.named.wasm"
    fi
    if $split; then
        build_split_wasm app "$next" "$run_wasm_opt" "$report_named" "$run_esbuild" || { [[ -n ${report_named:-} ]] && rm -f "$report_named"; return 1; }
    else
        build_wasm_variant app "$next" "$run_wasm_opt" "$report_named" "$run_esbuild" || { [[ -n ${report_named:-} ]] && rm -f "$report_named"; return 1; }
    fi
    copy_inter_faces "${artifact%.wasm}.d" "$next" || { [[ -n ${report_named:-} ]] && rm -f "$report_named"; return 1; }
    copy_math_assets "${artifact%.wasm}.d" "$next" || { [[ -n ${report_named:-} ]] && rm -f "$report_named"; return 1; }
    copy_highlights_wasm "${artifact%.wasm}.d" "$next" || { [[ -n ${report_named:-} ]] && rm -f "$report_named"; return 1; }
    copy_mermaid_wasm "${artifact%.wasm}.d" "$next" "$run_wasm_opt" || { [[ -n ${report_named:-} ]] && rm -f "$report_named"; return 1; }
    copy_spell_wasm "${artifact%.wasm}.d" "$next" "$run_wasm_opt" || { [[ -n ${report_named:-} ]] && rm -f "$report_named"; return 1; }
    copy_i18n_blobs "${artifact%.wasm}.d" "$next" || { [[ -n ${report_named:-} ]] && rm -f "$report_named"; return 1; }
    if $dual_gpu; then
        if $split; then
            build_split_wasm app-webgl "$next" "$run_wasm_opt" "" "$run_esbuild" --features "$resolved_webgl_feature" || { [[ -n ${report_named:-} ]] && rm -f "$report_named"; return 1; }
            verify_dual_split_manifests "$next/split-manifest.json" "$next/split-manifest-webgl.json" || { [[ -n ${report_named:-} ]] && rm -f "$report_named"; return 1; }
        else
            build_wasm_variant app-webgl "$next" "$run_wasm_opt" "" "$run_esbuild" --features "$resolved_webgl_feature" || { [[ -n ${report_named:-} ]] && rm -f "$report_named"; return 1; }
        fi
        copy_i18n_blobs "${artifact%.wasm}.d" "$next" || { [[ -n ${report_named:-} ]] && rm -f "$report_named"; return 1; }
    fi
    if $split; then
        if [[ ! -f "$script_dir/web-chunk-loader.mjs" ]]; then
            echo "missing Rune split chunk loader: $script_dir/web-chunk-loader.mjs" >&2
            [[ -n ${report_named:-} ]] && rm -f "$report_named"
            return 1
        fi
        cp "$script_dir/web-chunk-loader.mjs" "$next/chunk-loader.js" || { [[ -n ${report_named:-} ]] && rm -f "$report_named"; return 1; }
    fi
    stamp_side_assets "$next" || { [[ -n ${report_named:-} ]] && rm -f "$report_named"; return 1; }
    if $dual_gpu; then
        if [[ ! -f "$script_dir/web-loader.mjs" ]]; then
            echo "missing Rune dual-GPU loader: $script_dir/web-loader.mjs" >&2
            [[ -n ${report_named:-} ]] && rm -f "$report_named"
            return 1
        fi
        cp "$script_dir/web-loader.mjs" "$next/loader.js" || { [[ -n ${report_named:-} ]] && rm -f "$report_named"; return 1; }
        stamp_loader_versions "$next" "$build_wasm_features" || { [[ -n ${report_named:-} ]] && rm -f "$report_named"; return 1; }
    fi
    if $precompress; then
        precompress_staged_assets "$next" "$precompress_br" "$precompress_gz" || { [[ -n ${report_named:-} ]] && rm -f "$report_named"; return 1; }
    fi
    write_assets_manifest "$next" "$build_wasm_features" || { [[ -n ${report_named:-} ]] && rm -f "$report_named"; return 1; }
    if $immutable; then
        stage_immutable_entries "$next" || { [[ -n ${report_named:-} ]] && rm -f "$report_named"; return 1; }
    fi
    if $sw; then
        write_service_worker "$next" "$immutable" || { [[ -n ${report_named:-} ]] && rm -f "$report_named"; return 1; }
    fi
    local publish_split_active=false
    if $split && ! $split_instrument; then
        publish_split_active=true
    fi
    publish_staged_output "$next" "$out" "$publish_split_active" "$keep_chunks" "$keep_releases" || { [[ -n ${report_named:-} ]] && rm -f "$report_named"; return 1; }
    if $html; then
        if [[ ! -e $out/index.html ]] || grep -qF "$marker" "$out/index.html"; then
            write_html "$build_wasm_features" || { [[ -n ${report_named:-} ]] && rm -f "$report_named"; return 1; }
        else
            if [[ $report_format == json ]]; then
                echo "Kept $out/index.html: it has no generated-by marker." >&2
            else
                echo "Kept $out/index.html: it has no generated-by marker."
            fi
        fi
    fi
    if $watch; then
        cat > "$out/reload.js" <<'JS' || { [[ -n ${report_named:-} ]] && rm -f "$report_named"; return 1; }
// Swaps the running dev Wasm module in place (falling back to a full page reload)
// when web-build.sh --watch finishes a build.
(() => {
    const url = new URL('.stamp', document.currentScript?.src ?? location.href);
    let last;
    let busy = false;
    const timer = setInterval(async () => {
        if (busy) return;
        busy = true;
        try {
            const stamp = await (await fetch(url, { cache: 'no-store' })).text();
            if (last !== undefined && stamp !== last) {
                try { window.__runeDevSave?.(); } catch {}
                if (typeof window.__runeDevReload === 'function') {
                    try {
                        if (await window.__runeDevReload(stamp)) {
                            last = stamp;
                            return;
                        }
                    } catch {}
                }
                clearInterval(timer);
                location.reload();
                return;
            }
            last = stamp;
        } catch {} finally {
            busy = false;
        }
    }, 500);
})();
JS
        echo "$(date +%s)-$RANDOM" > "$out/.stamp" || { [[ -n ${report_named:-} ]] && rm -f "$report_named"; return 1; }
    else
        rm -f "$out/reload.js" "$out/.stamp" || { [[ -n ${report_named:-} ]] && rm -f "$report_named"; return 1; }
    fi
    if $size_report; then
        local report_src="${report_named:-$out/app_bg.wasm}" report_manifest="" report_webgl_wasm="" report_webgl_manifest="" report_rc=0
        if $split && [[ -f "$out/split-manifest.json" ]]; then
            report_manifest="$out/split-manifest.json"
        fi
        if $dual_gpu && [[ -f "$out/app-webgl_bg.wasm" ]]; then
            report_webgl_wasm="$out/app-webgl_bg.wasm"
            if $split && [[ -f "$out/split-manifest-webgl.json" ]]; then
                report_webgl_manifest="$out/split-manifest-webgl.json"
            fi
        fi
        run_size_report "$out/app_bg.wasm" "$report_src" "$report_format" "$report_manifest" "$report_webgl_wasm" "$report_webgl_manifest" || report_rc=$?
        [[ -n ${report_named:-} ]] && rm -f "$report_named"
        (( report_rc == 0 )) || return "$report_rc"
        if [[ $report_format == json ]]; then
            echo "Built $profile in $((SECONDS - start)) s. Static folder: $out" >&2
        else
            if $dual_gpu && ! $dev; then
                print_wasm_sizes
            fi
            echo "Built $profile in $((SECONDS - start)) s. Static folder: $out"
        fi
    else
        $dev || print_wasm_sizes
        echo "Built $profile in $((SECONDS - start)) s. Static folder: $out"
    fi
}

if ! $watch; then
    build_once
    exit
fi
echo "Watching. Serve the folder with: python3 -m http.server 8000 -d $out (then open http://localhost:8000)"
# Poll the workspace members' files, skipping build output and Cargo's target directory, and
# return once one changed after the build started (so an edit made during a build is not lost)
# or one appeared or went away.
wait_for_change() {
    META=$meta python3 - "$out" "$1" <<'PY'
import json, os, sys, time
def canon(path):
    return os.path.normcase(os.path.realpath(path))
out, since = sys.argv[1], float(sys.argv[2])
m = json.loads(os.environ["META"])
root = m["workspace_root"]
target = m.get("target_directory")
dirs = {os.path.dirname(p["manifest_path"]) for p in m["packages"]}
def scan():
    excluded = {canon(p) for p in (out, target) if p}
    seen = {}
    paths = [os.path.join(root, "Cargo.toml"), os.path.join(root, "Cargo.lock")]
    for top in dirs:
        for here, subdirs, files in os.walk(top):
            subdirs[:] = [d for d in subdirs if d not in ("target", "node_modules") and not d.startswith(".")
                          and canon(os.path.join(here, d)) not in excluded]
            paths += [os.path.join(here, f) for f in files]
    for path in paths:
        try: seen[path] = os.stat(path).st_mtime
        except OSError: pass
    return seen
first = scan()
while True:
    now = scan()
    if now.keys() != first.keys() or max(now.values(), default=0) >= since: break
    time.sleep(0.3)
PY
}
while true; do
    started=$(py_lf -c 'import time; print(time.time())')
    build_once || echo "Build failed; waiting for the next change." >&2
    wait_for_change "$started"
done
