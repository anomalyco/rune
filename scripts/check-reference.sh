#!/bin/sh
# Invoke on a build worker through the build queue. GPU is headless but still needs an adapter.
set -eu

usage() {
    cat <<'EOF'
usage: scripts/check-reference.sh [--gpu]

Options:
  --gpu       Also run GPU differential and effect-blending tests
  -h, --help  Show this help message and exit
EOF
}

run_gpu=0
while [ "$#" -gt 0 ]; do
    case "$1" in
        --gpu)
            run_gpu=1
            shift
            ;;
        -h|--help)
            usage
            exit 0
            ;;
        *)
            printf 'error: unknown option: %s\n' "$1" >&2
            usage >&2
            exit 2
            ;;
    esac
done

export RUSTC_WRAPPER=
export RUSTFLAGS="${RUSTFLAGS:-} -C llvm-args=-fp-contract=off"
cargo test --locked -p rune-ref --test reference --test alloc
cargo test --locked -p rune --test alloc
if [ "$run_gpu" -eq 1 ]; then
    cargo test --locked -p rune-ref --features gpu --test differential -- --test-threads=1 --nocapture
    cargo test --locked -p rune-ref --features gpu --test fx_blend -- --test-threads=1
fi
