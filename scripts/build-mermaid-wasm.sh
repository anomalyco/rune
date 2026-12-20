#!/usr/bin/env bash
# Builds the standalone lazy-loaded `mermaid.wasm` module from `tools/mermaid-wasm/`.
# Usage: scripts/build-mermaid-wasm.sh [--out PATH] [--no-opt]
set -euo pipefail

out=""
opt=true
while (($#)); do
    case "$1" in
        --out) out=${2:?--out needs a path}; shift 2 ;;
        --no-opt) opt=false; shift ;;
        -h|--help)
            echo "usage: scripts/build-mermaid-wasm.sh [--out PATH] [--no-opt]"
            exit 0
            ;;
        *) echo "unknown option: $1" >&2; exit 2 ;;
    esac
done

repo_root=$(cd "$(dirname "$0")/.." && pwd)
guest_dir="$repo_root/tools/mermaid-wasm"
target_dir="$repo_root/target/mermaid-wasm"
out=${out:-"$target_dir/mermaid.wasm"}

cargo=${CARGO:-$(rustup which cargo 2>/dev/null || command -v cargo)}
if [[ -z ${RUSTUP_TOOLCHAIN:-} ]] && toolchain=$(rustup show active-toolchain 2>/dev/null); then
    export RUSTUP_TOOLCHAIN=${toolchain%% *}
fi

cargo_home=${CARGO_HOME:-"$HOME/.cargo"}
extra_rustflags=(
    "--remap-path-prefix=$repo_root=/rune"
    "--remap-path-prefix=$HOME=/home"
    "--remap-path-prefix=$cargo_home=/cargo"
    "-C"
    "link-arg=--max-memory=67108864"
)

sep=$'\x1f'
encoded_rustflags=""
append_encoded_rustflags() {
    local item
    for item in "$@"; do
        if [[ -n $encoded_rustflags ]]; then
            encoded_rustflags+="${sep}${item}"
        else
            encoded_rustflags="$item"
        fi
    done
}

if [[ ${CARGO_ENCODED_RUSTFLAGS+x} ]]; then
    encoded_rustflags="$CARGO_ENCODED_RUSTFLAGS"
elif [[ -n ${RUSTFLAGS:-} ]]; then
    existing_rustflags=()
    IFS=$' \t\n' read -r -d '' -a existing_rustflags < <(printf '%s' "${RUSTFLAGS//$'\r'/ }") || true
    if ((${#existing_rustflags[@]})); then
        append_encoded_rustflags "${existing_rustflags[@]}"
    fi
fi
append_encoded_rustflags "${extra_rustflags[@]}"
unset RUSTFLAGS

CARGO_PROFILE_RELEASE_OPT_LEVEL=z \
CARGO_PROFILE_RELEASE_LTO=true \
CARGO_PROFILE_RELEASE_CODEGEN_UNITS=1 \
CARGO_PROFILE_RELEASE_DEBUG=0 \
CARGO_PROFILE_RELEASE_STRIP=true \
CARGO_ENCODED_RUSTFLAGS="$encoded_rustflags" \
"$cargo" build --locked --release --target wasm32-unknown-unknown \
    --manifest-path "$guest_dir/Cargo.toml" \
    --target-dir "$target_dir"

built="$target_dir/wasm32-unknown-unknown/release/mermaid_wasm.wasm"
mkdir -p "$(dirname "$out")"
if $opt && command -v wasm-opt >/dev/null 2>&1; then
    wasm-opt -Oz --enable-bulk-memory --enable-nontrapping-float-to-int --enable-sign-ext --enable-reference-types \
        "$built" -o "$out.tmp"
    mv -f "$out.tmp" "$out"
else
    cp "$built" "$out"
fi

if command -v python3 >/dev/null 2>&1; then
    python3 -c 'import gzip,pathlib,sys; p=pathlib.Path(sys.argv[1]); b=p.read_bytes(); print(f"{p}: {len(b):,} bytes raw, {len(gzip.compress(b,mtime=0)):,} bytes gzip")' "$out"
fi