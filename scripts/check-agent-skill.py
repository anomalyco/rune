#!/usr/bin/env python3
"""Verify skills/**/*.md relative links and backticked core API identifiers.

Checks:
1. Every relative Markdown link resolves to an existing file or directory inside the repo.
2. Every backticked `El::*`, `Cx::*`, `Tx::*`, `App::*`, or `AppSpec::*` identifier appears in
   `docs/api-index.md`.
"""

from __future__ import annotations

import pathlib
import re
import sys

ROOT = pathlib.Path(__file__).resolve().parent.parent
SKILLS_DIR = ROOT / "skills"
API_INDEX = ROOT / "docs" / "api-index.md"

LINK_RE = re.compile(r"\[[^\]]+\]\(([^)]+)\)")
CODE_RE = re.compile(r"`([^`\n]+)`")
API_RE = re.compile(r"\b((?:El|Cx|Tx|App|AppSpec)::[A-Za-z_][A-Za-z0-9_]*)\b")
INDEX_ENTRY_RE = re.compile(r"^- `((?:El|Cx|Tx|App|AppSpec)::[A-Za-z_][A-Za-z0-9_]*)")


def load_api_index() -> set[str]:
    names: set[str] = set()
    for line in API_INDEX.read_text(encoding="utf-8").splitlines():
        match = INDEX_ENTRY_RE.match(line)
        if match:
            names.add(match.group(1))
    return names


def check_file(path: pathlib.Path, api_names: set[str]) -> list[str]:
    errors: list[str] = []
    rel = path.relative_to(ROOT).as_posix()
    text = path.read_text(encoding="utf-8")

    for lineno, line in enumerate(text.splitlines(), start=1):
        for match in LINK_RE.finditer(line):
            target = match.group(1).strip()
            if target.startswith(("http://", "https://", "mailto:", "#")):
                continue
            target_path = target.split("#", 1)[0]
            if not target_path:
                continue
            resolved = (path.parent / target_path).resolve()
            if ROOT not in resolved.parents and resolved != ROOT:
                errors.append(f"{rel}:{lineno}: link escapes repository: {target}")
            elif not resolved.exists():
                errors.append(f"{rel}:{lineno}: broken relative link: {target}")

        for code_match in CODE_RE.finditer(line):
            for api_match in API_RE.finditer(code_match.group(1)):
                ident = api_match.group(1)
                if ident not in api_names:
                    errors.append(f"{rel}:{lineno}: unknown API identifier `{ident}` (not in docs/api-index.md)")

    return errors


def main() -> int:
    if not SKILLS_DIR.is_dir():
        print("skills/ directory not found", file=sys.stderr)
        return 1
    if not API_INDEX.is_file():
        print("docs/api-index.md not found", file=sys.stderr)
        return 1

    api_names = load_api_index()
    files = sorted(SKILLS_DIR.rglob("*.md"))
    if not files:
        print("no markdown files found under skills/", file=sys.stderr)
        return 1

    errors: list[str] = []
    for path in files:
        errors.extend(check_file(path, api_names))

    if errors:
        for err in errors:
            print(err, file=sys.stderr)
        return 1

    print(f"checked {len(files)} skill file(s): ok")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
