#!/usr/bin/env bash
# Re-makes vendor/accesskit_unix: the accesskit_unix crate exactly as published on crates.io at
# <version>, without its integration tests, plus vendor/accesskit_unix.patch (a table cell with
# its row and column reaches AT-SPI as a TableCell, its place, span and table with it, which Orca
# reads with a merged cell; the published adapter registers no TableCell interface). Run it when
# AccessKit is bumped, then build: a patch that no longer applies fails here, and the change goes
# back in by hand. If upstream AccessKit takes the change, delete vendor/accesskit_unix and point
# `crates/rune/Cargo.toml` back at the crates.io release instead.
# Usage: scripts/vendor-accesskit-unix.sh <version>     e.g. scripts/vendor-accesskit-unix.sh 0.24.1
set -euo pipefail
cd "$(git rev-parse --show-toplevel)"
version="${1:?usage: scripts/vendor-accesskit-unix.sh <version>}"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
curl -fsSL "https://static.crates.io/crates/accesskit_unix/accesskit_unix-$version.crate" -o "$tmp/crate.tar.gz"
tar -xzf "$tmp/crate.tar.gz" -C "$tmp"
rm -rf vendor/accesskit_unix
mv "$tmp/accesskit_unix-$version" vendor/accesskit_unix
rm -rf vendor/accesskit_unix/tests
git apply --directory=vendor/accesskit_unix vendor/accesskit_unix.patch
echo "vendor/accesskit_unix: accesskit_unix $version + vendor/accesskit_unix.patch"
