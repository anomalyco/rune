#!/usr/bin/env python3
"""Unit tests for scripts/check_docs_sync.py."""

from __future__ import annotations

import tempfile
import unittest
from pathlib import Path

import check_docs_sync


def write_file(path: Path, content: str) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(content, encoding="utf-8")


def make_fixture(root: Path) -> None:
    write_file(
        root / "docs" / "api-index.md",
        "\n".join(
            [
                "# API Index",
                "## El (2)",
                "- `El::live_offset(self, value: impl Into<Binding<[f32; 2]>>) -> Self`",
                "- `El::on_press(self) -> Self`",
                "## App (2)",
                "- `App::menu_item(self, item: MenuItem<S>) -> Self`",
                "- `App::on_key_capture(self) -> Self`",
                "## AppSpec (3)",
                "- `AppSpec.init: fn() -> S`",
                "- `AppSpec.on_key: Option<fn()>`",
                "- `AppSpec::new(title: &str) -> Self`",
            ]
        )
        + "\n",
    )
    write_file(
        root / "crates" / "rune" / "README.md",
        "Use `AppSpec::new`, `AppSpec.init`, `AppSpec.on_key`, `App::menu_item`, `El::live_offset`.\n",
    )
    write_file(root / "examples" / "hello" / "Cargo.toml", '[package]\nname = "hello"\n')
    write_file(
        root / "examples" / "README.md",
        "# Examples\n\n| Example | Notes |\n| --- | --- |\n| [`hello`](hello) | Minimal |\n",
    )
    write_file(
        root / "crates" / "rune-cli" / "src" / "args" / "help.rs",
        'const BUILTIN_SUMMARIES: &[(&str, &str)] = &[\n    ("new", "New app"),\n    ("preview", "Preview"),\n    ("help", "Help"),\n];\n',
    )
    write_file(
        root / "crates" / "rune-cli" / "README.md",
        "# rune-cli\n\n## Commands\n\n- `rune new <name>` — new\n- `rune preview` — preview\n- `rune help [cmd]` — help\n- `rune --list` — list\n\n## Other\n\n- `rune custom` — external\n",
    )


class CheckDocsSyncTests(unittest.TestCase):
    def test_clean_fixture_passes(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            make_fixture(root)
            self.assertEqual(check_docs_sync.check_all(root), [])

    def test_catches_nonexistent_method_and_field_notation_drift(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            make_fixture(root)
            write_file(
                root / "crates" / "rune" / "README.md",
                "\n".join(
                    [
                        "Stale method `App::tray` and `El::live_translate`.",
                        "Wrong separator `AppSpec::init` and `AppSpec.new`.",
                        "Nonexistent field `AppSpec.bogus`.",
                        "Brace group `El::{on_press, missing_fn}`.",
                        "```rust",
                        "// Fenced code blocks are ignored: `App::not_checked_in_fence`",
                        "```",
                    ]
                )
                + "\n",
            )
            errors = check_docs_sync.check_api_refs(root)
            joined = "\n".join(errors)
            self.assertIn("`App::tray` not found", joined)
            self.assertIn("`El::live_translate` not found", joined)
            self.assertIn("`AppSpec::init` is a struct field", joined)
            self.assertIn("`AppSpec.new` is a method", joined)
            self.assertIn("`AppSpec.bogus` not found", joined)
            self.assertIn("`El::missing_fn` not found", joined)
            self.assertNotIn("not_checked_in_fence", joined)

    def test_catches_missing_and_stale_examples(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            make_fixture(root)
            write_file(root / "examples" / "extra" / "Cargo.toml", '[package]\nname = "extra"\n')
            write_file(
                root / "examples" / "README.md",
                "# Examples\n\n| Example | Notes |\n| --- | --- |\n| [`hello`](hello) | Minimal |\n| [`ghost`](ghost) | Missing dir |\n",
            )
            errors = check_docs_sync.check_examples_index(root)
            joined = "\n".join(errors)
            self.assertIn("missing tracked example `extra`", joined)
            self.assertIn("indexed example `ghost` has no examples/ghost/Cargo.toml", joined)

    def test_catches_missing_and_unknown_cli_commands(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            make_fixture(root)
            write_file(
                root / "crates" / "rune-cli" / "README.md",
                "# rune-cli\n\n## Commands\n\n- `rune new <name>` — new\n- `rune bogus` — stale\n- `rune --list` — list\n",
            )
            errors = check_docs_sync.check_cli_commands(root)
            joined = "\n".join(errors)
            self.assertIn("missing built-in command `rune preview`", joined)
            self.assertIn("missing built-in command `rune help`", joined)
            self.assertIn("documented command `rune bogus` is not in BUILTIN_SUMMARIES", joined)

    def test_repo_passes(self) -> None:
        repo_root = Path(__file__).resolve().parent.parent
        self.assertEqual(check_docs_sync.check_all(repo_root), [])


if __name__ == "__main__":
    unittest.main()
