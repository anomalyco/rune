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

repo_root=$(cd -- "$(dirname -- "$0")/.." && pwd)
guest_dir="$repo_root/tools/mermaid-wasm"
target_dir="$repo_root/target/mermaid-wasm"
out=${out:-"$target_dir/mermaid.wasm"}

cargo=${CARGO:-$(rustup which cargo 2>/dev/null || command -v cargo)}
cargo=${cargo%$'\r'}
if [[ -z ${RUSTUP_TOOLCHAIN:-} ]] && toolchain=$(rustup show active-toolchain 2>/dev/null); then
    toolchain=${toolchain%$'\r'}
    export RUSTUP_TOOLCHAIN=${toolchain%% *}
fi

cargo_home="${CARGO_HOME:-$HOME/.cargo}"
sep=$'\x1f'
encoded_rustflags=""
append_encoded() {
    local item
    for item; do
        if [[ -n $encoded_rustflags ]]; then
            encoded_rustflags="${encoded_rustflags}${sep}${item}"
        else
            encoded_rustflags="$item"
        fi
    done
}

if [[ -n ${CARGO_ENCODED_RUSTFLAGS+x} ]]; then
    encoded_rustflags="$CARGO_ENCODED_RUSTFLAGS"
elif [[ -n ${RUSTFLAGS:-} ]]; then
    normalized_rustflags=${RUSTFLAGS//[$'\r\n\f\v']/ }
    existing_flags=()
    IFS=$' \t\n' read -r -d '' -a existing_flags <<< "$normalized_rustflags" || true
    append_encoded ${existing_flags[@]+"${existing_flags[@]}"}
fi
unset RUSTFLAGS

append_encoded \
    "--remap-path-prefix=$repo_root=/rune" \
    "--remap-path-prefix=$HOME=/home" \
    "--remap-path-prefix=$cargo_home=/cargo" \
    -C \
    "link-arg=--max-memory=67108864"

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
mkdir -p -- "$(dirname -- "$out")"
if $opt && command -v wasm-opt >/dev/null 2>&1; then
    wasm-opt -Oz --enable-bulk-memory --enable-nontrapping-float-to-int --enable-sign-ext --enable-reference-types \
        "$built" -o "$out.tmp"
    mv -f -- "$out.tmp" "$out"
else
    cp -- "$built" "$out"
fi

if command -v python3 >/dev/null 2>&1; then
    python3 -c 'import gzip,pathlib,sys; p=pathlib.Path(sys.argv[1]); b=p.read_bytes(); print(f"{p}: {len(b):,} bytes raw, {len(gzip.compress(b,mtime=0)):,} bytes gzip")' "$out"
fi