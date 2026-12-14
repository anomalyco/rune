#!/usr/bin/env bash
# Run from the app's Cargo workspace. Produces a static, HTTPS-hostable folder.
set -euo pipefail
script_dir=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
usage="usage: web-build.sh PACKAGE [--example NAME] [--features LIST] [--no-default-features] [--out DIR] [--opt] [--size] [--size-report|--report] [--report-json] [--dev] [--watch] [--no-html] [--names] [--dual-gpu] [--webgl-feature FEATURE]"
print_help() {
    cat <<EOF
$usage

Options:
  --example NAME         Build Cargo example NAME instead of the default cdylib/bin target
  --features LIST        Pass --features LIST to cargo build
  --no-default-features  Pass --no-default-features to cargo build
  --out DIR              Output directory (default: target/web)
  --opt                  Run wasm-opt -Oz (requires binaryen's wasm-opt on PATH)
  --size                 Size-optimized release preset: opt-level=z, fat LTO,
                         codegen-units=1, panic=abort, plus wasm-opt -Oz when available
  --size-report, --report
                         Print per-section and per-crate wasm byte breakdown (raw, gzip,
                         and brotli), using twiggy when installed or the built-in parser
  --report-json          Emit the size report as JSON (implies --size-report)
  --dev                  Fast unoptimized debug build (skips --opt and --size)
  --watch                Rebuild on workspace file changes and reload the page
  --no-html              Do not generate or update index.html
  --names                Keep the wasm function-name section in release builds
  --dual-gpu, --split-webgl
                         Build slim WebGPU (app) and WebGL2 fallback (app-webgl) variants
                         with runtime loader.js selection
  --webgl-feature FEATURE
                         Cargo feature for the WebGL2 variant (default: crate webgl or rune/webgl)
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
size=false
size_report=false
report_format=text
dev=false
watch=false
html=true
names=false
dual_gpu=false
webgl_feature=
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
        --size) size=true; shift ;;
        --size-report|--report|--size-report=text|--report=text) size_report=true; shift ;;
        --size-report=json|--report=json|--report-json) size_report=true; report_format=json; shift ;;
        --dev) dev=true; shift ;;
        --watch) watch=true; shift ;;
        --no-html) html=false; shift ;;
        --names) names=true; shift ;;
        --dual-gpu|--split-webgl) dual_gpu=true; shift ;;
        --webgl-feature) webgl_feature=${2:?--webgl-feature needs a feature name}; shift 2 ;;
        -h|--help) print_help; exit 0 ;;
        *) echo "unknown option: $1" >&2; echo "$usage" >&2; exit 2 ;;
    esac
done
# Build with the toolchain's own cargo rather than a `cargo` wrapper on PATH, which may run
# the build on another machine and leave no wasm here. Set CARGO to choose a cargo binary.
cargo=${CARGO:-$(rustup which cargo 2>/dev/null || command -v cargo)}
# Calling the toolchain's cargo directly skips rustup's proxy, so pin the toolchain for the
# rustc it runs too: build scripts compile outside the repo, where rust-toolchain.toml can't reach.
if [[ -z ${RUSTUP_TOOLCHAIN:-} ]] && toolchain=$(rustup show active-toolchain 2>/dev/null); then
    export RUSTUP_TOOLCHAIN=${toolchain%% *}
fi
meta=$("$cargo" metadata --format-version 1 --no-deps)
selection=$(python3 -c '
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
        [[ -n $member ]] && build+=(--config "profile.web-dev.package.\"$member\".opt-level=1")
    done < <(python3 -c '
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
else
    profile=release
    build=(--release)
    if $size; then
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
args=(--lib)
artifact="$target/wasm32-unknown-unknown/$profile/${name//-/_}.wasm"
if [[ $kind == example ]]; then args=(--example "$name"); artifact="$target/wasm32-unknown-unknown/$profile/examples/$name.wasm"; fi
if [[ $kind == bin ]]; then args=(--bin "$name"); artifact="$target/wasm32-unknown-unknown/$profile/$name.wasm"; fi
version=$(python3 -c 'import sys,tomllib; print(next(p["version"] for p in tomllib.load(open(sys.argv[1],"rb"))["package"] if p["name"]=="wasm-bindgen"))' "$root/Cargo.lock")
if ! command -v wasm-bindgen >/dev/null || [[ $(wasm-bindgen --version) != "wasm-bindgen $version" ]]; then
    echo "Install the matching CLI: cargo install wasm-bindgen-cli --version $version --locked" >&2
    exit 2
fi
marker='<!-- generated by rune web-build.sh: delete this line to keep your own edits -->'

file_sha256_16() {
    local hash
    hash=$(python3 -c 'import hashlib, pathlib, sys; print(hashlib.sha256(pathlib.Path(sys.argv[1]).read_bytes()).hexdigest()[:16])' "$1") || return 1
    printf '%s\n' "${hash%$'\r'}"
}

write_html() {
    local reload='' import='' load=''
    if $dual_gpu; then
        if $watch; then
            reload='<script src="reload.js"></script>'
            load="const v = Date.now(); const { bootRune } = await import('./loader.js?v=' + v); await bootRune({ cacheBust: v });"
        else
            local loader_hash
            loader_hash=$(file_sha256_16 "$out/loader.js") || return 1
            import="import { bootRune } from './loader.js?v=${loader_hash}';"
            load="await bootRune();"
        fi
    elif $watch; then
        reload='<script src="reload.js"></script>'
        load="const v = Date.now(); const { default: init } = await import('./app.js?v=' + v); await init({ module_or_path: './app_bg.wasm?v=' + v });"
    else
        local js_hash wasm_hash
        js_hash=$(file_sha256_16 "$out/app.js") || return 1
        wasm_hash=$(file_sha256_16 "$out/app_bg.wasm") || return 1
        import="import init from './app.js?v=${js_hash}';"
        load="await init({ module_or_path: './app_bg.wasm?v=${wasm_hash}' });"
    fi
    cat > "$out/index.html" <<HTML || return 1
<!doctype html>
$marker
<html lang="en">
<meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1,viewport-fit=cover">
<meta name="color-scheme" content="light dark">
<title>Rune</title>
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
</script>
</html>
HTML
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
        need_meta=$(python3 -c '
import sys, tomllib
pkgs = tomllib.load(open(sys.argv[1], "rb")).get("package", [])
font_pkgs = {"rune-text", "rune-ui-text", "rune", "rune-ui"}
print("1" if any(p.get("name") in font_pkgs and p.get("source") for p in pkgs) else "0")
' "$root/Cargo.lock") || return 1
        need_meta=${need_meta%$'\r'}
    fi
    if [[ -z $dir && $need_meta == 1 ]]; then
        local meta_args=(--format-version 1 --filter-platform wasm32-unknown-unknown)
        if (( ${#features[@]} )); then
            local pkg_manifest
            pkg_manifest=$(python3 -c '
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
        dir=$(python3 -c '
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
    if name in ("rune-text", "rune-ui-text"):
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
    return [p for p, n in entries if "embedded-fonts" in n.get("features", []) and not (has_dep and p.get("source") is None)]
text_embedded = with_embedded(text_pkgs)
rune_embedded = with_embedded(rune_pkgs)
# Prefer rune-text / rune-ui-text with crate-local assets/web (present in git, versioned vendor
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
        need_meta=$(python3 -c '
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
        dir=$(python3 -c '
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
        need_meta=$(python3 -c '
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
        dir=$(python3 -c '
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

run_size_report() {
    local shipped=$1 named=$2 fmt=$3 helper="$script_dir/wasm-size-report.mjs" py_helper="$script_dir/wasm-size-report.py"
    local args=(--wasm "$shipped" --named "$named")
    [[ $fmt == json ]] && args+=(--json)
    if [[ -f $helper ]] && command -v node >/dev/null 2>&1; then
        node "$helper" "${args[@]}"
    elif [[ -f $helper ]] && command -v bun >/dev/null 2>&1; then
        bun "$helper" "${args[@]}"
    else
        python3 "$py_helper" "${args[@]}"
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
    resolved=$(python3 -c '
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
# once `wasm` is cleared.
patch_wasm_bindgen_release() {
    local js_path=$1 dts_path=$2
    [[ -f $js_path ]] || return 0
    python3 - "$js_path" "$dts_path" <<'PY'
import pathlib, re, sys

js_path = pathlib.Path(sys.argv[1])
dts_path = pathlib.Path(sys.argv[2]) if len(sys.argv) > 2 else None
src = js_path.read_text(encoding="utf-8")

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
    js_path.write_text(src, encoding="utf-8")

if dts_path is not None and dts_path.is_file():
    dts = dts_path.read_text(encoding="utf-8")
    if "export function releaseInstance(" not in dts:
        if dts and not dts.endswith("\n"):
            dts += "\n"
        dts += "export function releaseInstance(): void;\n"
        dts_path.write_text(dts, encoding="utf-8")
PY
}

# Replaces wasm-bindgen's crate-disambiguator suffix on each `snippets/<crate>-<id>/` folder
# with the 16-hex SHA-256 of its file contents and rewrites `./snippets/<old>/` imports in the
# generated JS and `.d.ts` glue. Keeps Vite-clean static relative paths (no `?v=` on snippets)
# while ensuring a CDN never serves a stale snippet when JS changes under the same crate hash.
content_address_snippets() {
    local bindgen_dir=$1 out_name=$2
    [[ -d "$bindgen_dir/snippets" || -L "$bindgen_dir/snippets" ]] || return 0
    python3 - "$bindgen_dir" "$out_name" <<'PY'
import hashlib, os, pathlib, re, shutil, sys

bindgen_dir = pathlib.Path(sys.argv[1])
out_name = sys.argv[2]
snippets_dir = bindgen_dir / "snippets"
if snippets_dir.is_symlink():
    sys.exit(f"refusing symlink in wasm-bindgen snippets: {snippets_dir.relative_to(bindgen_dir).as_posix()}")
if not snippets_dir.is_dir():
    sys.exit(0)

for dirpath, dirnames, filenames in os.walk(snippets_dir, followlinks=False):
    for name in sorted(dirnames) + sorted(filenames):
        p = pathlib.Path(dirpath) / name
        if p.is_symlink():
            sys.exit(f"refusing symlink in wasm-bindgen snippets: {p.relative_to(bindgen_dir).as_posix()}")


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


renames = {}
entries = sorted(
    (d for d in snippets_dir.iterdir() if d.is_dir()),
    key=lambda d: d.name,
)
for d in entries:
    digest = hash_tree(d)
    prefix = re.sub(r"-[0-9a-f]{16}$", "", d.name)
    new_name = f"{prefix}-{digest}"
    if new_name == d.name:
        continue
    target = snippets_dir / new_name
    if target.exists():
        shutil.rmtree(d)
    else:
        d.rename(target)
    renames[d.name] = new_name

if not renames:
    sys.exit(0)

pattern = re.compile(
    r"(['\"])\./snippets/("
    + "|".join(re.escape(old) for old in sorted(renames, key=len, reverse=True))
    + r")/"
)

for fname in (f"{out_name}.js", f"{out_name}.d.ts"):
    fpath = bindgen_dir / fname
    if not fpath.is_file():
        continue
    text = fpath.read_text(encoding="utf-8")
    updated = pattern.sub(lambda m: f"{m.group(1)}./snippets/{renames[m.group(2)]}/", text)
    if updated != text:
        fpath.write_text(updated, encoding="utf-8", newline="\n")
PY
}

stamp_loader_versions() {
    local dir=$1
    local webgpu_js webgpu_wasm webgl_js webgl_wasm
    webgpu_js=$(file_sha256_16 "$dir/app.js") || return 1
    webgpu_wasm=$(file_sha256_16 "$dir/app_bg.wasm") || return 1
    webgl_js=$(file_sha256_16 "$dir/app-webgl.js") || return 1
    webgl_wasm=$(file_sha256_16 "$dir/app-webgl_bg.wasm") || return 1
    python3 - "$dir/loader.js" "$webgpu_js" "$webgpu_wasm" "$webgl_js" "$webgl_wasm" <<'PY'
import json, pathlib, sys

loader_path = pathlib.Path(sys.argv[1])
versions = {
    "webgpu": {"js": sys.argv[2], "wasm": sys.argv[3]},
    "webgl": {"js": sys.argv[4], "wasm": sys.argv[5]},
}
placeholder = "const BUILD_VERSIONS = null;"
src = loader_path.read_text(encoding="utf-8")
count = src.count(placeholder)
if count != 1:
    sys.exit(f"expected exactly 1 {placeholder!r} placeholder in {loader_path}, found {count}")
replacement = "const BUILD_VERSIONS = " + json.dumps(versions, separators=(",", ":")) + ";"
loader_path.write_text(src.replace(placeholder, replacement, 1), encoding="utf-8", newline="\n")
PY
}

build_wasm_variant() {
    local out_name=$1 next_dir=$2 run_wasm_opt=$3 named_copy=$4
    shift 4
    local extra=()
    if (($#)); then
        extra=("$@")
    fi
    "$cargo" build -p "$package" --target wasm32-unknown-unknown "${build[@]}" ${features[@]+"${features[@]}"} ${extra[@]+"${extra[@]}"} "${args[@]}" || return 1
    if [[ ! -f $artifact ]]; then
        echo "cargo finished but $artifact is missing. If cargo ran on another machine, set CARGO to a local cargo binary." >&2
        return 1
    fi
    # A release build drops the function-name section (over 40% of an unoptimized wasm); a `--dev`
    # build, or `--names` for profiling, keeps it so panics and profiles name their functions.
    # `--size-report` keeps the name section on a temporary copy so the shipped wasm stays stripped.
    local keep_names=false need_named_copy=false
    ($dev || $names) && keep_names=true
    [[ -n $named_copy ]] && need_named_copy=true
    local bindgen_dir="$next_dir/.bindgen-$out_name"
    rm -rf "$bindgen_dir" || return 1
    mkdir -p "$bindgen_dir" || return 1
    local bindgen=(--target web --out-dir "$bindgen_dir" --out-name "$out_name")
    ($keep_names || $need_named_copy) || bindgen+=(--remove-name-section)
    wasm-bindgen "${bindgen[@]}" "$artifact" || { rm -rf "$bindgen_dir"; return 1; }
    patch_wasm_bindgen_release "$bindgen_dir/${out_name}.js" "$bindgen_dir/${out_name}.d.ts" || { rm -rf "$bindgen_dir"; return 1; }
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
    if $run_wasm_opt; then
        local keep=()
        ($keep_names || $need_named_copy) && keep=(-g)
        wasm-opt -Oz ${keep[@]+"${keep[@]}"} --enable-bulk-memory --enable-nontrapping-float-to-int --enable-sign-ext --enable-reference-types \
            "$next_dir/${out_name}_bg.wasm" -o "$next_dir/${out_name}_bg.opt.wasm" || return 1
        mv "$next_dir/${out_name}_bg.opt.wasm" "$next_dir/${out_name}_bg.wasm" || return 1
    fi
    if $need_named_copy; then
        cp "$next_dir/${out_name}_bg.wasm" "$named_copy" || { rm -f "$named_copy"; return 1; }
        strip_wasm_name_section "$named_copy" "$next_dir/${out_name}_bg.wasm" || { rm -f "$named_copy"; return 1; }
    fi
}

print_wasm_sizes() {
    if $dual_gpu; then
        python3 -c '
import gzip, pathlib, sys
wp, gp = pathlib.Path(sys.argv[1]), pathlib.Path(sys.argv[2])
wb, gb = wp.read_bytes(), gp.read_bytes()
wg, gg = len(gzip.compress(wb, mtime=0)), len(gzip.compress(gb, mtime=0))
print(f"webgpu  {wp}: {len(wb):,} bytes raw, {wg:,} bytes gzip")
print(f"webgl   {gp}: {len(gb):,} bytes raw, {gg:,} bytes gzip ({len(gb) - len(wb):+,} raw, {gg - wg:+,} gzip)")
' "$out/app_bg.wasm" "$out/app-webgl_bg.wasm"
    else
        python3 -c 'import gzip,pathlib,sys; p=pathlib.Path(sys.argv[1]); b=p.read_bytes(); print(f"{p}: {len(b):,} bytes raw, {len(gzip.compress(b,mtime=0)):,} bytes gzip")' "$out/app_bg.wasm"
    fi
}

resolved_webgl_feature=
if $dual_gpu; then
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
        need_meta=$(python3 -c '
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
        mm_dir=$(python3 -c '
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
        if $run_opt; then
            local keep=()
            $names && keep=(-g)
            wasm-opt -Oz ${keep[@]+"${keep[@]}"} --enable-bulk-memory --enable-nontrapping-float-to-int --enable-sign-ext --enable-reference-types \
                "$built" -o "$dest/mermaid.wasm" || return 1
        else
            cp "$built" "$dest/mermaid.wasm" || return 1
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
        need_meta=$(python3 -c '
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
            pkg_manifest=$(python3 -c '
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
        sp_dir=$(python3 -c '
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
        if $run_opt; then
            local keep=()
            $names && keep=(-g)
            wasm-opt -Oz ${keep[@]+"${keep[@]}"} --enable-bulk-memory --enable-nontrapping-float-to-int --enable-sign-ext --enable-reference-types \
                "$built" -o "$dest/spell.wasm" || return 1
        else
            cp "$built" "$dest/spell.wasm" || return 1
        fi
    fi
}

# Publishes staged files from `$next` into `$out` non-destructively (installing each file
# individually without `rm -rf` on shared directories such as `math/` or `snippets/`), records
# sorted relative POSIX file paths in `.rune-web-build-manifest`, prunes only exact stale file
# paths from the previous manifest, and removes now-empty subdirectories bottom-up with `rmdir`.
publish_staged_output() {
    local next_dir=$1 out_dir=$2
    python3 - "$next_dir" "$out_dir" <<'PY'
import os, pathlib, sys

next_dir = pathlib.Path(sys.argv[1])
out_dir = pathlib.Path(sys.argv[2])
manifest_name = ".rune-web-build-manifest"
prev_manifest = out_dir / manifest_name
next_manifest = next_dir / manifest_name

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
    "Inter-Regular.ttf",
    "Inter-Medium.ttf",
    "Inter-SemiBold.ttf",
    "highlights.wasm",
    "mermaid.wasm",
    "spell.wasm",
}
MANAGED_DIRS = {"snippets", "math"}


def is_allowed_manifest_path(rel: str) -> bool:
    if not rel or rel.startswith("/") or "\\" in rel:
        return False
    parts = rel.split("/")
    if any(p in ("", ".", "..") or ":" in p for p in parts):
        return False
    if rel in (manifest_name, "index.html"):
        return False
    if len(parts) == 1:
        return parts[0] in MANAGED_FILES
    return parts[0] in MANAGED_DIRS


new_files = []
for dirpath, dirnames, filenames in os.walk(next_dir, followlinks=False):
    dirnames.sort()
    filenames.sort()
    for name in filenames:
        p = pathlib.Path(dirpath) / name
        rel = p.relative_to(next_dir).as_posix()
        if rel in (manifest_name, "index.html"):
            continue
        if p.is_symlink():
            sys.exit(f"refusing symlink in staged web build output: {rel}")
        new_files.append(rel)

new_files.sort()
new_set = set(new_files)
next_manifest.write_text("".join(f"{rel}\n" for rel in new_files), encoding="utf-8", newline="\n")

prev_entries = set()
to_prune = []
if prev_manifest.is_file():
    for raw in prev_manifest.read_text(encoding="utf-8").splitlines():
        rel = raw.rstrip("\r")
        if is_allowed_manifest_path(rel):
            prev_entries.add(rel)
            if rel not in new_set:
                to_prune.append(rel)

if "loader.js" in new_set and "loader.js" not in prev_entries:
    existing_loader = out_dir / "loader.js"
    if existing_loader.exists() or existing_loader.is_symlink():
        is_rune_loader = False
        if existing_loader.is_file() and not existing_loader.is_symlink():
            try:
                existing_text = existing_loader.read_text(encoding="utf-8")
            except (OSError, UnicodeDecodeError):
                existing_text = ""
            is_rune_loader = (
                "export async function bootRune(" in existing_text
                or "Runtime GPU variant loader for `scripts/web-build.sh --dual-gpu`" in existing_text
            )
        if not is_rune_loader:
            sys.exit(
                f"refusing to overwrite existing custom {existing_loader}: "
                "not tracked in .rune-web-build-manifest and missing Rune web-loader marker"
            )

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
    if $opt; then
        run_wasm_opt=true
    elif $size; then
        if command -v wasm-opt >/dev/null 2>&1; then
            run_wasm_opt=true
        else
            echo "note: wasm-opt not found; skipping -Oz pass (install binaryen for smaller output)" >&2
        fi
    fi
    local report_named=""
    if $size_report && ! ($dev || $names); then
        report_named="$out/.wasm-size-report.named.wasm"
    fi
    build_wasm_variant app "$next" "$run_wasm_opt" "$report_named" || { [[ -n ${report_named:-} ]] && rm -f "$report_named"; return 1; }
    copy_inter_faces "${artifact%.wasm}.d" "$next" || { [[ -n ${report_named:-} ]] && rm -f "$report_named"; return 1; }
    copy_math_assets "${artifact%.wasm}.d" "$next" || { [[ -n ${report_named:-} ]] && rm -f "$report_named"; return 1; }
    copy_highlights_wasm "${artifact%.wasm}.d" "$next" || { [[ -n ${report_named:-} ]] && rm -f "$report_named"; return 1; }
    copy_mermaid_wasm "${artifact%.wasm}.d" "$next" "$run_wasm_opt" || { [[ -n ${report_named:-} ]] && rm -f "$report_named"; return 1; }
    copy_spell_wasm "${artifact%.wasm}.d" "$next" "$run_wasm_opt" || { [[ -n ${report_named:-} ]] && rm -f "$report_named"; return 1; }
    if $dual_gpu; then
        build_wasm_variant app-webgl "$next" "$run_wasm_opt" "" --features "$resolved_webgl_feature" || { [[ -n ${report_named:-} ]] && rm -f "$report_named"; return 1; }
        if [[ ! -f "$script_dir/web-loader.mjs" ]]; then
            echo "missing Rune dual-GPU loader: $script_dir/web-loader.mjs" >&2
            [[ -n ${report_named:-} ]] && rm -f "$report_named"
            return 1
        fi
        cp "$script_dir/web-loader.mjs" "$next/loader.js" || { [[ -n ${report_named:-} ]] && rm -f "$report_named"; return 1; }
        stamp_loader_versions "$next" || { [[ -n ${report_named:-} ]] && rm -f "$report_named"; return 1; }
    fi
    publish_staged_output "$next" "$out" || { [[ -n ${report_named:-} ]] && rm -f "$report_named"; return 1; }
    if $html; then
        if [[ ! -e $out/index.html ]] || grep -qF "$marker" "$out/index.html"; then
            write_html || { [[ -n ${report_named:-} ]] && rm -f "$report_named"; return 1; }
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
// Reloads the page when web-build.sh --watch finishes a build.
(() => {
    const url = new URL('.stamp', document.currentScript?.src ?? location.href);
    let last;
    const timer = setInterval(async () => {
        try {
            const stamp = await (await fetch(url, { cache: 'no-store' })).text();
            if (last !== undefined && stamp !== last) {
                clearInterval(timer);
                try { window.__runeDevSave?.(); } catch {}
                location.reload();
                return;
            }
            last = stamp;
        } catch {}
    }, 500);
})();
JS
        echo "$(date +%s)-$RANDOM" > "$out/.stamp" || { [[ -n ${report_named:-} ]] && rm -f "$report_named"; return 1; }
    else
        rm -f "$out/reload.js" "$out/.stamp" || { [[ -n ${report_named:-} ]] && rm -f "$report_named"; return 1; }
    fi
    if $size_report; then
        local report_src="${report_named:-$out/app_bg.wasm}" report_rc=0
        run_size_report "$out/app_bg.wasm" "$report_src" "$report_format" || report_rc=$?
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
# Poll the workspace members' files, skipping build output, and return once one changed after
# the build started (so an edit made during a build is not lost) or one appeared or went away.
wait_for_change() {
    META=$meta python3 - "$out" "$1" <<'PY'
import json, os, sys, time
out, since = os.path.realpath(sys.argv[1]), float(sys.argv[2])
m = json.loads(os.environ["META"])
root = m["workspace_root"]
dirs = {os.path.dirname(p["manifest_path"]) for p in m["packages"]}
def scan():
    seen = {}
    paths = [os.path.join(root, "Cargo.toml"), os.path.join(root, "Cargo.lock")]
    for top in dirs:
        for here, subdirs, files in os.walk(top):
            subdirs[:] = [d for d in subdirs if d not in ("target", "node_modules") and not d.startswith(".")
                          and os.path.realpath(os.path.join(here, d)) != out]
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
    started=$(python3 -c 'import time; print(time.time())')
    build_once || echo "Build failed; waiting for the next change." >&2
    wait_for_change "$started"
done
