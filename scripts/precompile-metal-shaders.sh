#!/bin/sh
# Regenerates crates/rune-render/src/shaders/uber.metallib (wgpu's Metal backend), crates/rune-render/src/shaders/uber_native.metallib
# (Rune's own, `metal-backend`) and crates/rune-render/src/uber/metallib_hash.rs from
# crates/rune-render/src/shaders/{clip,shader}.wgsl using wgpu::naga and Xcode's Metal toolchain, the Windfoil
# variant's crates/rune-render/src/shaders/uber_windfoil{,_native}.metallib and crates/rune-render/src/uber/windfoil_hash.rs, then
# the split native Metal libraries and tables:
# - Core:       crates/rune-gpu/src/shaders/builtin_native{,_ios,_ios_sim}.metallib + crates/rune-gpu/src/metal/builtin_table.rs
#               (flat-frame shaders only; macOS excludes duplicate uber_classic/uber_windfoil; iOS keeps them)
# - Effects:    crates/rune-gpu/src/shaders/effects_native{,_ios,_ios_sim}.metallib + crates/rune-gpu/src/metal/effects_table.rs
#               (lazily registered offscreen layer effects, blur-atlas, drop-shadow, scroll-fade-blur, backdrop-blur, and mipmap shaders)
# - rune-fx:    crates/rune-fx/src/shaders/fx_native{,_ios,_ios_sim}.metallib + crates/rune-fx/src/metal_table.rs
# - rune-light: crates/rune-light/src/shaders/light_native{,_ios,_ios_sim}.metallib + crates/rune-light/src/metal_table.rs
# - rune-media: crates/rune-media/shaders/metal/video_native{,_ios,_ios_sim}.metallib + crates/rune-media/src/native_surface/metal_table.rs
# Pass `--builtin-only` to regenerate only the split core + crate-local native Metal libraries and tables.
# App builds embed the committed libraries and do not run xcrun. Needs a Mac with a GPU.
set -eu

cd "$(dirname "$0")/.."

builtin_only=0
for arg in "$@"; do
    case "$arg" in
        --builtin-only) builtin_only=1 ;;
        *)
            echo "usage: $0 [--builtin-only]" >&2
            exit 2
            ;;
    esac
done

if ! xcrun -sdk macosx --find metal >/dev/null 2>&1; then
    echo "error: xcrun -sdk macosx metal not found (install Xcode or Metal Toolchain)" >&2
    exit 1
fi

tmp="$(mktemp -d "${TMPDIR:-/tmp}/rune-metallib.XXXXXX")"
trap 'rm -rf "$tmp"' EXIT

if [ "$builtin_only" -eq 0 ]; then
if ! cargo test --locked -p rune --features metal-backend --lib render::test_suites::metallib_suite::tests::dump_uber_msl -- --ignored --exact --nocapture >"$tmp/dump.txt" 2>&1; then
    cat "$tmp/dump.txt" >&2
    exit 1
fi

python3 - "$tmp/dump.txt" "$tmp" <<'PY'
import pathlib, re, sys

text = pathlib.Path(sys.argv[1]).read_text()
out = pathlib.Path(sys.argv[2])

def extract(tag: str) -> str:
    m = re.search(rf"---BEGIN_{tag}---\n(.*?)\n?---END_{tag}---", text, re.S)
    if not m:
        raise SystemExit(f"missing {tag} in dump output")
    return m.group(1)

(out / "wgsl.blake3").write_text(extract("WGSL_BLAKE3").strip())
(out / "msl.blake3").write_text(extract("MSL_BLAKE3").strip())
(out / "flags.txt").write_text(extract("METAL_FLAGS").strip())
(out / "abi.fnv64").write_text(extract("ABI_FNV64").strip())
(out / "options.fnv64").write_text(extract("OPTIONS_FNV64").strip())
(out / "vs.metal").write_text(extract("VS_MSL") + "\n")
(out / "fs.metal").write_text(extract("FS_MSL") + "\n")
(out / "native.blake3").write_text(extract("NATIVE_MSL_BLAKE3").strip())
(out / "native_flags.txt").write_text(extract("NATIVE_METAL_FLAGS").strip())
(out / "native_vs.metal").write_text(extract("NATIVE_VS_MSL") + "\n")
(out / "native_fs.metal").write_text(extract("NATIVE_FS_MSL") + "\n")
(out / "windfoil.blake3").write_text(extract("WINDFOIL_WGSL_BLAKE3").strip())
(out / "windfoil_abi.fnv64").write_text(extract("WINDFOIL_ABI_FNV64").strip())
(out / "windfoil_vs.metal").write_text(extract("WINDFOIL_VS_MSL") + "\n")
(out / "windfoil_fs.metal").write_text(extract("WINDFOIL_FS_MSL") + "\n")
(out / "windfoil_native_vs.metal").write_text(extract("WINDFOIL_NATIVE_VS_MSL") + "\n")
(out / "windfoil_native_fs.metal").write_text(extract("WINDFOIL_NATIVE_FS_MSL") + "\n")
PY

flags="$(cat "$tmp/flags.txt")"
# shellcheck disable=SC2086
xcrun -sdk macosx metal $flags -c "$tmp/vs.metal" -o "$tmp/vs.air"
# shellcheck disable=SC2086
xcrun -sdk macosx metal $flags -c "$tmp/fs.metal" -o "$tmp/fs.air"
xcrun -sdk macosx metallib "$tmp/vs.air" "$tmp/fs.air" -o crates/rune-render/src/shaders/uber.metallib

native_flags="$(cat "$tmp/native_flags.txt")"
# shellcheck disable=SC2086
xcrun -sdk macosx metal $native_flags -c "$tmp/native_vs.metal" -o "$tmp/native_vs.air"
# shellcheck disable=SC2086
xcrun -sdk macosx metal $native_flags -c "$tmp/native_fs.metal" -o "$tmp/native_fs.air"
xcrun -sdk macosx metallib "$tmp/native_vs.air" "$tmp/native_fs.air" -o crates/rune-render/src/shaders/uber_native.metallib

python3 - "$tmp" crates/rune-render/src/shaders/uber.metallib crates/rune-render/src/uber/metallib_hash.rs crates/rune-render/src/shaders/uber_native.metallib <<'PY'
import pathlib, sys

tmp = pathlib.Path(sys.argv[1])
metallib_path = pathlib.Path(sys.argv[2])
hash_rs_path = pathlib.Path(sys.argv[3])

wgsl_hash = (tmp / "wgsl.blake3").read_text().strip()
msl_hash = (tmp / "msl.blake3").read_text().strip()
native_hash = (tmp / "native.blake3").read_text().strip()
data = metallib_path.read_bytes()

def fnv64(data):
    h = 0xcbf29ce484222325
    for b in data:
        h = ((h ^ b) * 0x100000001b3) & 0xFFFFFFFFFFFFFFFF
    return h

h = fnv64(data)
native_h = fnv64(pathlib.Path(sys.argv[4]).read_bytes())
native_cfg = '#[cfg(all(any(test, feature = "test-hooks"), target_os = "macos", feature = "metal-backend"))]\n'

hash_rs_path.write_text(
    "// Generated by scripts/precompile-metal-shaders.sh, or refreshed from the freshness test when MSL is unchanged.\n"
    '#[cfg(any(test, feature = "test-hooks", target_os = "macos"))]\n'
    f'pub const UBER_WGSL_BLAKE3: &str = "{wgsl_hash}";\n'
    '#[cfg(any(test, feature = "test-hooks", target_os = "macos"))]\n'
    f'pub const UBER_ABI_FNV64: u64 = 0x{(tmp / "abi.fnv64").read_text().strip()};\n'
    '#[cfg(all(any(test, feature = "test-hooks"), target_os = "macos"))]\n'
    f'pub const UBER_MSL_OPTIONS_FNV64: u64 = 0x{(tmp / "options.fnv64").read_text().strip()};\n'
    '#[cfg(all(any(test, feature = "test-hooks"), target_os = "macos"))]\n'
    f'pub const UBER_MSL_BLAKE3: &str = "{msl_hash}";\n'
    '#[cfg(any(test, feature = "test-hooks"))]\n'
    f"pub const UBER_METALLIB_FNV64: u64 = 0x{h:016x};\n"
    + native_cfg
    + f'pub const UBER_NATIVE_MSL_BLAKE3: &str = "{native_hash}";\n'
    + native_cfg
    + f"pub const UBER_NATIVE_METALLIB_FNV64: u64 = 0x{native_h:016x};\n"
)
print(f"wrote {metallib_path} ({len(data)} bytes, fnv64=0x{h:016x})")
PY

# The Windfoil uber variant (crates/rune-render/src/variant.rs), which only a renderer drawing
# glyphs from outlines loads: uber_windfoil.metallib (wgpu) and uber_windfoil_native.metallib (Rune's).
# shellcheck disable=SC2086
xcrun -sdk macosx metal $flags -c "$tmp/windfoil_vs.metal" -o "$tmp/windfoil_vs.air"
# shellcheck disable=SC2086
xcrun -sdk macosx metal $flags -c "$tmp/windfoil_fs.metal" -o "$tmp/windfoil_fs.air"
xcrun -sdk macosx metallib "$tmp/windfoil_vs.air" "$tmp/windfoil_fs.air" -o crates/rune-render/src/shaders/uber_windfoil.metallib
# shellcheck disable=SC2086
xcrun -sdk macosx metal $native_flags -c "$tmp/windfoil_native_vs.metal" -o "$tmp/windfoil_native_vs.air"
# shellcheck disable=SC2086
xcrun -sdk macosx metal $native_flags -c "$tmp/windfoil_native_fs.metal" -o "$tmp/windfoil_native_fs.air"
xcrun -sdk macosx metallib "$tmp/windfoil_native_vs.air" "$tmp/windfoil_native_fs.air" -o crates/rune-render/src/shaders/uber_windfoil_native.metallib
printf '%s\n' \
    "// Generated by scripts/precompile-metal-shaders.sh. Empty until a Mac has built uber_windfoil.metallib." \
    "pub const WINDFOIL_WGSL_BLAKE3: &str = \"$(cat "$tmp/windfoil.blake3")\";" \
    "pub const WINDFOIL_ABI_FNV64: u64 = 0x$(cat "$tmp/windfoil_abi.fnv64");" \
    > crates/rune-render/src/uber/windfoil_hash.rs
echo "wrote crates/rune-render/src/shaders/uber_windfoil.metallib and uber_windfoil_native.metallib"
else
native_flags="$(python3 - <<'PY'
import pathlib, re
src = pathlib.Path("crates/rune-render/src/metallib.rs").read_text()
m = re.search(r'pub const NATIVE_METAL_COMPILE_FLAGS:\s*&str\s*=\s*"([^"]+)";', src, re.S)
if not m:
    raise SystemExit("missing NATIVE_METAL_COMPILE_FLAGS in crates/rune-render/src/metallib.rs")
print(m.group(1))
PY
)"
fi

# Capture every built-in pipeline once (core, uber, rune-fx, rune-light, rune-media), compile
# every unique MSL module to .air for macOS, iOS and the iOS simulator, then partition into
# core + crate-local .metallib archives and tables. MSL 3.0 needs macOS 13 and iOS 16.
# RUNE_DISABLE_METALLIB makes the uber shaders compile from WGSL so iOS captures them too.
cap="$tmp/capture"
mkdir -p "$cap"
if ! RUNE_GPU_BACKEND=metal RUNE_DISABLE_METALLIB=1 RUNE_METAL_CAPTURE="$cap" cargo test --locked -p rune-light --features rune/metal-backend --test builtin_shaders >"$tmp/capture.txt" 2>&1; then
    cat "$tmp/capture.txt" >&2
    exit 1
fi
ios_flags="$(echo "$native_flags" | sed 's/-mmacosx-version-min=13.0/-mios-version-min=16.0/')"
sim_flags="$(echo "$native_flags" | sed 's/-mmacosx-version-min=13.0/-mios-simulator-version-min=16.0/')"
for target in "macosx:$native_flags" "iphoneos:$ios_flags" "iphonesimulator:$sim_flags"; do
    sdk="${target%%:*}"
    flags="${target#*:}"
    mkdir -p "$cap/$sdk"
    export sdk flags
    # shellcheck disable=SC2016
    find "$cap" -maxdepth 1 -name '*.metal' -print0 | xargs -0 -P 8 -n 1 sh -c 'xcrun -sdk "$sdk" metal $flags -Wno-unused-variable -c "$1" -o "$(dirname "$1")/$sdk/$(basename "${1%.metal}").air"' sh
done

python3 - "$cap" <<'PY'
import pathlib, subprocess, sys

cap = pathlib.Path(sys.argv[1])

groups_tsv = cap / "groups.tsv"
if not groups_tsv.exists():
    raise SystemExit("missing groups.tsv in capture directory")

source_to_group = {}
source_names = {}
for line in groups_tsv.read_text().splitlines():
    if not line.strip():
        continue
    h, grp, name = line.split("\t", 2)
    source_to_group[h] = grp
    source_names[h] = name

captured_sources = sorted(p.stem for p in cap.glob("*.source"))
unknown = [h for h in captured_sources if h not in source_to_group]
if unknown:
    raise SystemExit(f"captured unclassified shader hashes (add to builtin_shader_inventory): {unknown}")
captured_set = set(captured_sources)
missing_sources = sorted(
    (grp, source_names[h], h)
    for h, grp in source_to_group.items()
    if h not in captured_set
)
if missing_sources:
    summary = ", ".join(f"{grp}:{name} ({h})" for grp, name, h in missing_sources)
    raise SystemExit(f"expected shaders from groups.tsv were not captured: {summary}")

buckets = {
    "core_macos": {"sources": set(), "rows": [], "spaces": set()},
    "core_ios": {"sources": set(), "rows": [], "spaces": set()},
    "effects": {"sources": set(), "rows": [], "spaces": set()},
    "fx": {"sources": set(), "rows": [], "spaces": set()},
    "light": {"sources": set(), "rows": [], "spaces": set()},
    "media": {"sources": set(), "rows": [], "spaces": set()},
}

for h in captured_sources:
    grp = source_to_group[h]
    if grp == "core":
        buckets["core_macos"]["sources"].add(h)
        buckets["core_ios"]["sources"].add(h)
    elif grp == "uber":
        buckets["core_ios"]["sources"].add(h)
    elif grp in ("effects", "fx", "light", "media"):
        buckets[grp]["sources"].add(h)
    else:
        raise SystemExit(f"unknown shader group {grp!r} for {h}")

sources_with_rows = set()
for row_path in sorted(cap.glob("*.row")):
    key = row_path.stem
    meta_path = cap / f"{key}.meta"
    if not meta_path.exists():
        raise SystemExit(f"missing {meta_path}")
    src_hash, space = meta_path.read_text().strip().split()
    grp = source_to_group.get(src_hash)
    if grp is None:
        raise SystemExit(f"pipeline {key} references unclassified source {src_hash}")
    sources_with_rows.add(src_hash)
    row = row_path.read_text()
    if grp == "core":
        target_buckets = ("core_macos", "core_ios")
    elif grp == "uber":
        target_buckets = ("core_ios",)
    elif grp in ("effects", "fx", "light", "media"):
        target_buckets = (grp,)
    else:
        raise SystemExit(f"unknown shader group {grp!r} for pipeline {key}")
    for b in target_buckets:
        buckets[b]["rows"].append(row)
        buckets[b]["spaces"].add(space)

missing_pipelines = sorted(
    (grp, source_names[h], h)
    for h, grp in source_to_group.items()
    if h not in sources_with_rows
)
if missing_pipelines:
    summary = ", ".join(f"{grp}:{name} ({h})" for grp, name, h in missing_pipelines)
    raise SystemExit(f"expected shaders emitted zero precompiled pipelines: {summary}")

for bucket_name, data in buckets.items():
    if not data["sources"] or not data["rows"] or not data["spaces"]:
        raise SystemExit(
            f"incomplete bucket {bucket_name!r}: sources={len(data['sources'])}, "
            f"rows={len(data['rows'])}, spaces={len(data['spaces'])}"
        )

link_plan = [
    ("macosx", "core_macos", "crates/rune-gpu/src/shaders/builtin_native.metallib"),
    ("iphoneos", "core_ios", "crates/rune-gpu/src/shaders/builtin_native_ios.metallib"),
    ("iphonesimulator", "core_ios", "crates/rune-gpu/src/shaders/builtin_native_ios_sim.metallib"),
    ("macosx", "effects", "crates/rune-gpu/src/shaders/effects_native.metallib"),
    ("iphoneos", "effects", "crates/rune-gpu/src/shaders/effects_native_ios.metallib"),
    ("iphonesimulator", "effects", "crates/rune-gpu/src/shaders/effects_native_ios_sim.metallib"),
    ("macosx", "fx", "crates/rune-fx/src/shaders/fx_native.metallib"),
    ("iphoneos", "fx", "crates/rune-fx/src/shaders/fx_native_ios.metallib"),
    ("iphonesimulator", "fx", "crates/rune-fx/src/shaders/fx_native_ios_sim.metallib"),
    ("macosx", "light", "crates/rune-light/src/shaders/light_native.metallib"),
    ("iphoneos", "light", "crates/rune-light/src/shaders/light_native_ios.metallib"),
    ("iphonesimulator", "light", "crates/rune-light/src/shaders/light_native_ios_sim.metallib"),
    ("macosx", "media", "crates/rune-media/shaders/metal/video_native.metallib"),
    ("iphoneos", "media", "crates/rune-media/shaders/metal/video_native_ios.metallib"),
    ("iphonesimulator", "media", "crates/rune-media/shaders/metal/video_native_ios_sim.metallib"),
]

for sdk, bucket_name, out_rel in link_plan:
    out_path = pathlib.Path(out_rel)
    out_path.parent.mkdir(parents=True, exist_ok=True)
    airs = [str(cap / sdk / f"{s}.air") for s in sorted(buckets[bucket_name]["spaces"])]
    if not airs:
        raise SystemExit(f"no .air inputs for {out_rel} ({bucket_name})")
    subprocess.run(["xcrun", "-sdk", sdk, "metallib", *airs, "-o", str(out_path)], check=True)
    print(f"wrote {out_rel} ({out_path.stat().st_size} bytes, {len(airs)} functions)")

def fmt_sources(sources):
    return "".join(f'    "{h}",\n' for h in sorted(sources))

def fmt_rows(rows):
    return "".join(rows)

core_table_path = pathlib.Path("crates/rune-gpu/src/metal/builtin_table.rs")
core_table_path.write_text(
    "// Generated by scripts/precompile-metal-shaders.sh: core built-in shaders' WGSL hashes,\n"
    "// and each precompiled pipeline's key, function, sized bindings, workgroup size and\n"
    "// workgroup memory sizes, sorted by key.\n"
    "//\n"
    "// macOS excludes duplicate uber_classic/uber_windfoil (loaded from uber*_native.metallib);\n"
    "// iOS and the iOS simulator keep them alongside the core shaders.\n"
    "#[cfg(any(target_os = \"macos\", test))]\n"
    "pub(crate) const MACOS_SOURCES: &[&str] = &[\n"
    f"{fmt_sources(buckets['core_macos']['sources'])}"
    "];\n\n"
    "#[cfg(any(not(target_os = \"macos\"), test))]\n"
    "pub(crate) const IOS_SOURCES: &[&str] = &[\n"
    f"{fmt_sources(buckets['core_ios']['sources'])}"
    "];\n\n"
    "#[cfg(target_os = \"macos\")]\n"
    "const SOURCES: &[&str] = MACOS_SOURCES;\n"
    "#[cfg(not(target_os = \"macos\"))]\n"
    "const SOURCES: &[&str] = IOS_SOURCES;\n\n"
    "/// A precompiled pipeline: its key, its function, the storage bindings whose sizes it reads,\n"
    "/// its workgroup size and its `var<workgroup>` memory sizes.\n"
    "type Function = crate::BuiltinMetalFunction;\n\n"
    "#[cfg(any(target_os = \"macos\", test))]\n"
    "#[rustfmt::skip]\n"
    "pub(crate) const MACOS_FUNCTIONS: &[Function] = &[\n"
    f"{fmt_rows(buckets['core_macos']['rows'])}"
    "];\n\n"
    "#[cfg(any(not(target_os = \"macos\"), test))]\n"
    "#[rustfmt::skip]\n"
    "pub(crate) const IOS_FUNCTIONS: &[Function] = &[\n"
    f"{fmt_rows(buckets['core_ios']['rows'])}"
    "];\n\n"
    "#[cfg(target_os = \"macos\")]\n"
    "const FUNCTIONS: &[Function] = MACOS_FUNCTIONS;\n"
    "#[cfg(not(target_os = \"macos\"))]\n"
    "const FUNCTIONS: &[Function] = IOS_FUNCTIONS;\n"
)

effects_table_path = pathlib.Path("crates/rune-gpu/src/metal/effects_table.rs")
effects_table_path.write_text(
    "// Generated by scripts/precompile-metal-shaders.sh: lazy offscreen layer-effects,\n"
    "// backdrop-blur, and mipmap precompiled Metal shaders' WGSL hashes and pipeline\n"
    "// entries, sorted by key.\n"
    "pub(super) static SOURCES: &[&str] = &[\n"
    f"{fmt_sources(buckets['effects']['sources'])}"
    "];\n\n"
    "type Function = crate::BuiltinMetalFunction;\n\n"
    "#[rustfmt::skip]\n"
    "pub(super) static FUNCTIONS: &[Function] = &[\n"
    f"{fmt_rows(buckets['effects']['rows'])}"
    "];\n"
)
print(
    f"wrote {effects_table_path} ({len(buckets['effects']['sources'])} shaders, "
    f"{len(buckets['effects']['rows'])} pipelines)"
)

crate_tables = [
    ("fx", "rune-fx", pathlib.Path("crates/rune-fx/src/metal_table.rs")),
    ("light", "rune-light", pathlib.Path("crates/rune-light/src/metal_table.rs")),
    ("media", "rune-media", pathlib.Path("crates/rune-media/src/native_surface/metal_table.rs")),
]

for bucket_name, label, path in crate_tables:
    path.write_text(
        f"// Generated by scripts/precompile-metal-shaders.sh: {label}'s precompiled Metal\n"
        "// shaders' WGSL hashes and pipeline entries, sorted by key.\n"
        "pub(crate) const SOURCES: &[&str] = &[\n"
        f"{fmt_sources(buckets[bucket_name]['sources'])}"
        "];\n\n"
        "pub(crate) type Function = (\n"
        "    &'static str,\n"
        "    &'static str,\n"
        "    &'static [(u32, u32)],\n"
        "    [u32; 3],\n"
        "    &'static [u32],\n"
        ");\n\n"
        "#[rustfmt::skip]\n"
        "pub(crate) const FUNCTIONS: &[Function] = &[\n"
        f"{fmt_rows(buckets[bucket_name]['rows'])}"
        "];\n"
    )
    print(f"wrote {path} ({len(buckets[bucket_name]['sources'])} shaders, {len(buckets[bucket_name]['rows'])} pipelines)")

print(
    f"wrote {core_table_path} (macOS: {len(buckets['core_macos']['sources'])} shaders / "
    f"{len(buckets['core_macos']['rows'])} pipelines; iOS: {len(buckets['core_ios']['sources'])} shaders / "
    f"{len(buckets['core_ios']['rows'])} pipelines)"
)
PY

if command -v rustfmt >/dev/null 2>&1; then
    rustfmt --edition 2024 \
        crates/rune-gpu/src/metal/builtin_table.rs \
        crates/rune-gpu/src/metal/effects_table.rs \
        crates/rune-fx/src/metal_table.rs \
        crates/rune-light/src/metal_table.rs \
        crates/rune-media/src/native_surface/metal_table.rs
fi