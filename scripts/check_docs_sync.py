#!/usr/bin/env python3
"""Verify hand-written Rune docs stay in sync with source and generated API indexes.

Checks:
1. Backticked `El::`, `Cx::`, `Tx::`, `App::`, `AppSpec::`, and `AppSpec.<field>`
   references in hand-written Markdown docs against `docs/api-index.md`.
2. Example package directories under `examples/` against `examples/README.md`.
3. Built-in CLI commands in `crates/rune-cli/src/args/help.rs` (`BUILTIN_SUMMARIES`)
   against the `## Commands` list in `crates/rune-cli/README.md`.
4. Workspace `crates/...` file, directory, glob, and link references in hand-written
   Markdown docs against the repository tree.
"""

from __future__ import annotations

import argparse
import glob
import re
import sys
from pathlib import Path

TARGET_TYPES = ("El", "Cx", "Tx", "App", "AppSpec")
SKIP_ROOT_DOCS = frozenset({"CHANGELOG.md", "CLAUDE.md", "SECURITY.md", "THIRD_PARTY_NOTICES.md"})

API_METHOD_RE = re.compile(r"^- `(El|Cx|Tx|App|AppSpec)::([A-Za-z_][A-Za-z0-9_]*)")
API_FIELD_RE = re.compile(r"^- `(El|Cx|Tx|App|AppSpec)\.([A-Za-z_][A-Za-z0-9_]*)")

CODE_SPAN_RE = re.compile(r"(`+)(?!`)(.+?)(?<!`)\1")
REF_RE = re.compile(r"\b(El|Cx|Tx|App|AppSpec)(::|\.)([A-Za-z_][A-Za-z0-9_]*)\b")
BRACE_REF_RE = re.compile(r"\b(El|Cx|Tx|App|AppSpec)::\{([^}]+)\}")
CRATE_PATH_RE = re.compile(r"(?<![A-Za-z0-9_./-])crates/[A-Za-z0-9_./*{},-]+")
BRACE_PATH_RE = re.compile(r"^(.*)\{([^}]+)\}(.*)$")
CRATE_LINK_RE = re.compile(r"\]\((crates/[^)#\s]+)(?:#[^)]+)?\)")

EXAMPLE_ROW_RE = re.compile(r"^\|\s*\[`([^`]+)`\]\(([^)]+)\)\s*\|")
CLI_BUILTIN_ENTRY_RE = re.compile(r'\(\s*"([a-z][a-z0-9-]*)"\s*,', re.MULTILINE)
CLI_README_CMD_RE = re.compile(r"^\s*-\s+`rune\s+([^\s`]+)")


def parse_api_index(index_path: Path) -> tuple[dict[str, set[str]], dict[str, set[str]]]:
    """Return (methods_by_owner, fields_by_owner) parsed from `docs/api-index.md`."""
    methods: dict[str, set[str]] = {owner: set() for owner in TARGET_TYPES}
    fields: dict[str, set[str]] = {owner: set() for owner in TARGET_TYPES}
    for line in index_path.read_text(encoding="utf-8").splitlines():
        m = API_METHOD_RE.match(line)
        if m:
            methods[m.group(1)].add(m.group(2))
            continue
        m = API_FIELD_RE.match(line)
        if m:
            fields[m.group(1)].add(m.group(2))
    return methods, fields


def collect_handwritten_docs(root: Path) -> list[Path]:
    """Return hand-written Markdown docs checked for stale public API references."""
    paths: set[Path] = set()
    for p in root.glob("*.md"):
        if p.name not in SKIP_ROOT_DOCS:
            paths.add(p)
    for p in root.glob("crates/*/README.md"):
        paths.add(p)
    examples_readme = root / "examples" / "README.md"
    if examples_readme.is_file():
        paths.add(examples_readme)
    for p in root.glob("examples/*/README.md"):
        paths.add(p)
    for rel in ("docs/memory.md", "docs/rust-best-practices.md"):
        p = root / rel
        if p.is_file():
            paths.add(p)
    return sorted(paths)


def collect_source_path_docs(root: Path) -> list[Path]:
    """Return hand-written Markdown docs checked for stale `crates/...` paths."""
    paths = set(collect_handwritten_docs(root))
    notices = root / "THIRD_PARTY_NOTICES.md"
    if notices.is_file():
        paths.add(notices)
    for p in root.glob("scripts/*/README.md"):
        paths.add(p)
    return sorted(paths)


def iter_non_fenced_lines(text: str):
    """Yield `(line_number, line)` for Markdown lines outside fenced code blocks."""
    in_fence = False
    fence_char = ""
    fence_len = 0
    for lineno, line in enumerate(text.splitlines(), 1):
        stripped = line.lstrip()
        if not in_fence:
            m = re.match(r"^(`{3,}|~{3,})", stripped)
            if m:
                in_fence = True
                fence_char = m.group(1)[0]
                fence_len = len(m.group(1))
                continue
        else:
            if stripped.startswith(fence_char * fence_len) and not stripped.strip(fence_char).strip():
                in_fence = False
                continue
            continue
        yield lineno, line


def iter_inline_code_spans(text: str):
    """Yield `(line_number, span_content)` for inline code spans outside fenced blocks."""
    for lineno, line in iter_non_fenced_lines(text):
        for m in CODE_SPAN_RE.finditer(line):
            yield lineno, m.group(2)


def check_api_refs(root: Path) -> list[str]:
    """Check backticked API references in hand-written docs against `docs/api-index.md`."""
    index_path = root / "docs" / "api-index.md"
    if not index_path.is_file():
        return [f"missing API index: {index_path.relative_to(root)}"]
    methods, fields = parse_api_index(index_path)
    errors: list[str] = []

    for doc in collect_handwritten_docs(root):
        rel = doc.relative_to(root).as_posix()
        text = doc.read_text(encoding="utf-8")
        for lineno, span in iter_inline_code_spans(text):
            for m in REF_RE.finditer(span):
                owner, sep, name = m.group(1), m.group(2), m.group(3)
                if sep == "::":
                    if name not in methods[owner]:
                        if name in fields[owner]:
                            errors.append(
                                f"{rel}:{lineno}: `{owner}::{name}` is a struct field, not an associated item — write `{owner}.{name}`"
                            )
                        else:
                            errors.append(
                                f"{rel}:{lineno}: `{owner}::{name}` not found in docs/api-index.md"
                            )
                elif sep == "." and owner == "AppSpec":
                    if name not in fields[owner]:
                        if name in methods[owner]:
                            errors.append(
                                f"{rel}:{lineno}: `{owner}.{name}` is a method, not a field — write `{owner}::{name}`"
                            )
                        else:
                            errors.append(
                                f"{rel}:{lineno}: `{owner}.{name}` not found in docs/api-index.md"
                            )

            for m in BRACE_REF_RE.finditer(span):
                owner, group = m.group(1), m.group(2)
                for ident in re.findall(r"[A-Za-z_][A-Za-z0-9_]*", group):
                    if ident not in methods[owner]:
                        if ident in fields[owner]:
                            errors.append(
                                f"{rel}:{lineno}: `{owner}::{{{ident}}}` is a struct field — write `{owner}.{ident}`"
                            )
                        else:
                            errors.append(
                                f"{rel}:{lineno}: `{owner}::{ident}` not found in docs/api-index.md"
                            )
    return errors


def check_examples_index(root: Path) -> list[str]:
    """Verify every `examples/<name>` crate is indexed in `examples/README.md` and vice versa."""
    examples_dir = root / "examples"
    readme = examples_dir / "README.md"
    if not readme.is_file():
        return ["missing examples/README.md"]

    actual = sorted(
        p.name for p in examples_dir.iterdir() if p.is_dir() and (p / "Cargo.toml").is_file()
    )
    actual_set = set(actual)

    indexed: list[str] = []
    seen: set[str] = set()
    errors: list[str] = []
    for lineno, line in enumerate(readme.read_text(encoding="utf-8").splitlines(), 1):
        m = EXAMPLE_ROW_RE.match(line)
        if not m:
            continue
        label, target = m.group(1).strip(), m.group(2).strip().rstrip("/")
        if target.startswith("./"):
            target = target[2:]
        if label != target:
            errors.append(
                f"examples/README.md:{lineno}: example label `{label}` does not match link target `{target}`"
            )
        if target in seen:
            errors.append(f"examples/README.md:{lineno}: duplicate example entry `{target}`")
        seen.add(target)
        indexed.append(target)

    for name in actual:
        if name not in seen:
            errors.append(f"examples/README.md: missing tracked example `{name}`")
    for name in indexed:
        if name not in actual_set:
            errors.append(
                f"examples/README.md: indexed example `{name}` has no examples/{name}/Cargo.toml"
            )
    return errors


def parse_cli_builtins(help_rs: Path) -> list[str]:
    """Extract built-in CLI command names from `BUILTIN_SUMMARIES` in `help.rs`."""
    text = help_rs.read_text(encoding="utf-8")
    m = re.search(r"const\s+BUILTIN_SUMMARIES\b.*?=\s*&\[(.*?)\];", text, re.DOTALL)
    if not m:
        raise ValueError(f"could not locate BUILTIN_SUMMARIES in {help_rs}")
    return CLI_BUILTIN_ENTRY_RE.findall(m.group(1))


def parse_cli_readme_commands(readme: Path) -> set[str]:
    """Extract built-in command names documented under `## Commands` in `crates/rune-cli/README.md`."""
    in_commands = False
    found: set[str] = set()
    for line in readme.read_text(encoding="utf-8").splitlines():
        if line.startswith("## "):
            if in_commands:
                break
            if line.strip() == "## Commands":
                in_commands = True
            continue
        if not in_commands:
            continue
        m = CLI_README_CMD_RE.match(line)
        if not m:
            continue
        cmd = m.group(1)
        if cmd.startswith("-"):
            continue
        found.add(cmd)
    return found


def check_cli_commands(root: Path) -> list[str]:
    """Verify `crates/rune-cli/README.md` documents every command in `BUILTIN_SUMMARIES`."""
    help_rs = root / "crates" / "rune-cli" / "src" / "args" / "help.rs"
    readme = root / "crates" / "rune-cli" / "README.md"
    if not help_rs.is_file():
        return ["missing crates/rune-cli/src/args/help.rs"]
    if not readme.is_file():
        return ["missing crates/rune-cli/README.md"]

    builtins = parse_cli_builtins(help_rs)
    builtin_set = set(builtins)
    documented = parse_cli_readme_commands(readme)

    errors: list[str] = []
    for cmd in builtins:
        if cmd not in documented:
            errors.append(
                f"crates/rune-cli/README.md: missing built-in command `rune {cmd}` from BUILTIN_SUMMARIES"
            )
    for cmd in sorted(documented - builtin_set):
        errors.append(
            f"crates/rune-cli/README.md: documented command `rune {cmd}` is not in BUILTIN_SUMMARIES"
        )
    return errors


def _expand_crate_path(raw: str) -> list[str]:
    bm = BRACE_PATH_RE.match(raw)
    if not bm:
        return [raw]
    prefix, body, suffix = bm.groups()
    return [f"{prefix}{part.strip()}{suffix}" for part in body.split(",") if part.strip()]


def _crate_path_exists(root: Path, candidate: str) -> bool:
    if "*" in candidate:
        return bool(glob.glob(str(root / candidate)))
    return (root / candidate).exists()


def check_source_paths(root: Path) -> list[str]:
    """Check `crates/...` file, directory, glob, and link references in docs."""
    errors: list[str] = []
    for doc in collect_source_path_docs(root):
        rel = doc.relative_to(root).as_posix()
        text = doc.read_text(encoding="utf-8")
        for lineno, line in iter_non_fenced_lines(text):
            for span_match in CODE_SPAN_RE.finditer(line):
                span = span_match.group(2)
                for m in CRATE_PATH_RE.finditer(span):
                    raw = m.group(0).rstrip(".,;:)")
                    if "..." in raw:
                        continue
                    for cand in _expand_crate_path(raw):
                        if not _crate_path_exists(root, cand):
                            errors.append(f"{rel}:{lineno}: `{cand}` does not exist")
            for m in CRATE_LINK_RE.finditer(line):
                target = m.group(1)
                if not (root / target).exists():
                    errors.append(f"{rel}:{lineno}: link target `{target}` does not exist")
    return errors


def check_all(root: Path) -> list[str]:
    """Run all hand-written documentation sync checks against `root`."""
    return [
        *check_api_refs(root),
        *check_examples_index(root),
        *check_cli_commands(root),
        *check_source_paths(root),
    ]


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--root",
        type=Path,
        default=Path(__file__).resolve().parent.parent,
        help="Repository root directory (defaults to parent of scripts/)",
    )
    args = parser.parse_args(argv)
    errors = check_all(args.root)
    if errors:
        for err in errors:
            print(err, file=sys.stderr)
        print(f"check_docs_sync: {len(errors)} drift issue(s) found", file=sys.stderr)
        return 1
    print("check_docs_sync: OK")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
