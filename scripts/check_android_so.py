#!/usr/bin/env python3
"""Verify that an Android shared library (.so) can be loaded by bionic's dynamic linker.

Checks that:
1. Every required exported symbol (for example `JNI_OnLoad`) is present in the library's
   defined dynamic symbol table.
2. Every `DT_NEEDED` shared library resolves in the Android NDK sysroot for the target clang.
3. Every strong undefined dynamic symbol (`U`) is provided by those `DT_NEEDED` libraries
   (weak undefined symbols `w` are ignored because bionic resolves missing weak symbols to null).
4. When `--max-tls-keys` is passed and `.symtab` is present, the number of unique
   `std::thread_local!` emulated-TLS key storage symbols (`RUST_STD_INTERNAL_VAL`) does not exceed
   the given limit (stripped libraries without `.symtab` skip this check with a note).

Usage:
    python3 scripts/check_android_so.py \
        --so target/x86_64-linux-android/debug/libandroid_hello.so \
        --clang "$CC_PATH" \
        --nm "$NDK_BIN/llvm-nm" \
        --readelf "$NDK_BIN/llvm-readelf" \
        --require-symbol JNI_OnLoad
"""

from __future__ import annotations

import argparse
from collections import deque
from pathlib import Path
import re
import subprocess
import sys
from typing import Callable, Iterable, Sequence

NEEDED_RE = re.compile(r"\(NEEDED\)\s+Shared library:\s+\[([^\]]+)\]")
# Matches Rust's per-`std::thread_local!` `os::Storage` static (both legacy/v0 mangled
# `21RUST_STD_INTERNAL_VAL` and demangled `::RUST_STD_INTERNAL_VAL`, including optional hashes
# and ThinLTO `.llvm.<id>` suffixes).
TLS_KEY_RE = re.compile(
    r"(?:^|::|(?<!\d)21)RUST_STD_INTERNAL_VAL(?:$|::|17h[0-9a-fA-F]{16}E|\.)"
)
# Defined data/BSS symbol types in `llvm-nm` (excludes `t`/`T` helper functions so `__getit` or
# `os::Storage::get` are never double-counted alongside the static storage symbol).
DATA_SYMBOL_KINDS = frozenset("bBdDgGrRsSuvV")


def strip_symbol_version(symbol: str) -> str:
    """Strip ELF symbol version suffixes such as `@LIBC` or `@@LIBC`."""
    at = symbol.find("@")
    return symbol if at == -1 else symbol[:at]


def parse_dt_needed(readelf_output: str) -> list[str]:
    """Return all `DT_NEEDED` library basenames from `llvm-readelf -d` output."""
    libs: list[str] = []
    seen: set[str] = set()
    for line in readelf_output.splitlines():
        match = NEEDED_RE.search(line)
        if match:
            lib = match.group(1).strip()
            if lib and lib not in seen:
                seen.add(lib)
                libs.append(lib)
    return libs


def parse_nm_undefined(nm_output: str) -> set[str]:
    """Return strong undefined dynamic symbols (`U`) from `llvm-nm -D --undefined-only`."""
    symbols: set[str] = set()
    for line in nm_output.splitlines():
        parts = line.split()
        if len(parts) == 2:
            kind, name = parts
        elif len(parts) >= 3:
            kind, name = parts[1], parts[2]
        else:
            continue
        if kind == "U":
            symbols.add(strip_symbol_version(name))
    return symbols


def parse_nm_defined(nm_output: str) -> set[str]:
    """Return defined dynamic symbols from `llvm-nm -D --defined-only`."""
    symbols: set[str] = set()
    for line in nm_output.splitlines():
        parts = line.split()
        if len(parts) >= 3:
            kind, name = parts[1], parts[2]
        elif len(parts) == 2:
            kind, name = parts
        else:
            continue
        if kind not in ("U", "u", "w", "v"):
            symbols.add(strip_symbol_version(name))
    return symbols


def parse_nm_tls_keys(nm_output: str) -> tuple[list[str], bool]:
    """Return `(sorted_tls_key_symbols, has_symtab)` from `llvm-nm --defined-only` output.

    `has_symtab` is `False` when no defined symbols were parsed (e.g. a stripped `.so`).
    """
    keys: set[str] = set()
    has_symtab = False
    for raw_line in nm_output.splitlines():
        line = raw_line.strip()
        if not line:
            continue
        parts = line.split(None, 2)
        if len(parts) == 3 and len(parts[1]) == 1:
            kind, name = parts[1], parts[2]
        elif len(parts) == 2 and len(parts[0]) == 1:
            kind, name = parts[0], parts[1]
        else:
            continue
        if kind in ("U", "w"):
            continue
        has_symtab = True
        if kind not in DATA_SYMBOL_KINDS:
            continue
        clean = strip_symbol_version(name)
        if TLS_KEY_RE.search(clean):
            keys.add(clean)
    return sorted(keys), has_symtab


def run_tool(cmd: Sequence[str]) -> str:
    proc = subprocess.run(cmd, check=False, capture_output=True, text=True)
    if proc.returncode != 0:
        detail = proc.stderr.strip() or proc.stdout.strip() or f"exit status {proc.returncode}"
        raise RuntimeError(f"command failed ({' '.join(cmd)}): {detail}")
    return proc.stdout


def inspect_tls_keys(
    so_path: Path,
    nm: str,
    runner: Callable[[Sequence[str]], str] = run_tool,
) -> list[str] | None:
    """Return sorted unique emulated-TLS key symbols from `.symtab`, or `None` if stripped."""
    try:
        output = runner([nm, "--defined-only", str(so_path)])
    except RuntimeError as exc:
        if "no symbols" in str(exc).lower():
            return None
        raise
    keys, has_symtab = parse_nm_tls_keys(output)
    return keys if has_symtab else None


def format_tls_key_error(so_name: str, keys: Sequence[str], max_tls_keys: int) -> str:
    preview = ", ".join(keys[:20])
    extra = f" (and {len(keys) - 20} more)" if len(keys) > 20 else ""
    return (
        f"{so_name} defines {len(keys)} std::thread_local! TLS key symbol(s), exceeding "
        f"--max-tls-keys {max_tls_keys}: {preview}{extra}"
    )


def resolve_ndk_lib(clang: str, lib_name: str, runner: Callable[[Sequence[str]], str]) -> Path | None:
    resolved = runner([clang, f"-print-file-name={lib_name}"]).strip()
    if not resolved or resolved == lib_name:
        return None
    path = Path(resolved)
    return path if path.is_file() else None


def verify_android_so(
    so_path: Path,
    clang: str,
    nm: str,
    readelf: str,
    require_symbols: Iterable[str] = (),
    runner: Callable[[Sequence[str]], str] = run_tool,
    resolve_lib: Callable[[str], Path | None] | None = None,
    max_tls_keys: int | None = None,
) -> tuple[list[str], int, int]:
    """Return `(errors, undefined_count, resolved_lib_count)` for `so_path`."""
    errors: list[str] = []

    defined_in_so = parse_nm_defined(runner([nm, "-D", "--defined-only", str(so_path)]))
    for req in require_symbols:
        if req not in defined_in_so:
            errors.append(f"required exported symbol missing from {so_path.name}: {req}")

    undefined = parse_nm_undefined(runner([nm, "-D", "--undefined-only", str(so_path)]))
    # Defined symbols in the .so itself are already satisfied even if also referenced.
    undefined -= defined_in_so

    needed_queue = deque(parse_dt_needed(runner([readelf, "-d", str(so_path)])))
    visited_libs: set[str] = set()
    provided: set[str] = set()
    resolved_count = 0

    resolver = resolve_lib or (lambda lib: resolve_ndk_lib(clang, lib, runner))

    while needed_queue:
        lib = needed_queue.popleft()
        if lib in visited_libs:
            continue
        visited_libs.add(lib)
        lib_path = resolver(lib)
        if lib_path is None:
            errors.append(f"DT_NEEDED library not found in NDK sysroot: {lib}")
            continue
        resolved_count += 1
        provided.update(parse_nm_defined(runner([nm, "-D", "--defined-only", str(lib_path)])))
        for transitive in parse_dt_needed(runner([readelf, "-d", str(lib_path)])):
            if transitive not in visited_libs:
                needed_queue.append(transitive)

    missing = sorted(undefined - provided)
    for sym in missing:
        errors.append(f"unresolved strong undefined symbol in {so_path.name}: {sym}")

    if max_tls_keys is not None:
        tls_keys = inspect_tls_keys(so_path, nm, runner=runner)
        if tls_keys is not None and len(tls_keys) > max_tls_keys:
            errors.append(format_tls_key_error(so_path.name, tls_keys, max_tls_keys))

    return errors, len(undefined), resolved_count


def main(argv: Sequence[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--so", required=True, type=Path, help="Path to the built Android .so")
    parser.add_argument("--clang", required=True, help="Path to target NDK clang wrapper")
    parser.add_argument("--nm", required=True, help="Path to NDK llvm-nm")
    parser.add_argument("--readelf", required=True, help="Path to NDK llvm-readelf")
    parser.add_argument(
        "--require-symbol",
        action="append",
        default=[],
        help="Symbol that must be exported by the .so (repeatable)",
    )
    parser.add_argument(
        "--max-tls-keys",
        type=int,
        default=None,
        help="Maximum allowed unique std::thread_local! key symbols in .symtab (skipped if stripped)",
    )
    args = parser.parse_args(argv)

    if args.max_tls_keys is not None and args.max_tls_keys < 0:
        parser.error("--max-tls-keys must be >= 0")

    if not args.so.is_file():
        print(f"error: shared library not found: {args.so}", file=sys.stderr)
        return 1

    tls_note = ""
    try:
        errors, undef_count, lib_count = verify_android_so(
            so_path=args.so,
            clang=args.clang,
            nm=args.nm,
            readelf=args.readelf,
            require_symbols=args.require_symbol,
            runner=run_tool,
        )
        if args.max_tls_keys is not None:
            tls_keys = inspect_tls_keys(args.so, args.nm, runner=run_tool)
            if tls_keys is None:
                tls_note = "; TLS keys: skipped (stripped .so has no .symtab)"
            else:
                tls_note = f"; TLS keys: {len(tls_keys)}/{args.max_tls_keys}"
                if len(tls_keys) > args.max_tls_keys:
                    errors.append(
                        format_tls_key_error(args.so.name, tls_keys, args.max_tls_keys)
                    )
    except RuntimeError as exc:
        print(f"error: {exc}", file=sys.stderr)
        return 1

    if errors:
        for err in errors:
            print(f"error: {err}", file=sys.stderr)
        return 1

    req_note = ""
    if args.require_symbol:
        req_note = f"; required exports present: {', '.join(args.require_symbol)}"
    print(
        f"Verified {args.so.name}: all {undef_count} strong undefined dynamic symbols "
        f"resolved across {lib_count} NDK DT_NEEDED libraries{req_note}{tls_note}"
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
