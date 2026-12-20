"""Regressions for scripts/file-size.sh (inline #[cfg(test)] counting, spaces, exceptions)."""
import os
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

sys.dont_write_bytecode = True

REPO_ROOT = Path(__file__).resolve().parent.parent
FILE_SIZE_SH = REPO_ROOT / "scripts" / "file-size.sh"
FOLDER_SHAPE_SH = REPO_ROOT / "scripts" / "folder-shape.sh"
SOFT_LIMIT = 800
HARD_LIMIT = 1500


def find_bash():
    if os.name == "nt":
        for candidate in (
            r"C:\Program Files\Git\bin\bash.exe",
            r"C:\Program Files\Git\usr\bin\bash.exe",
        ):
            if os.path.isfile(candidate):
                return candidate
    return shutil.which("bash")


def prod_block(count, *, after_blank=False):
    """Return exactly `count` production lines starting with a multi-line function."""
    lines = []
    if after_blank:
        lines.append("")
    lines.extend(["fn after() {", "    let x = 1;", "    let _ = x;", "}"])
    remaining = count - len(lines)
    assert remaining >= 0, f"need at least {len(lines)} lines, got {count}"
    lines.extend(f"fn p{i}() {{}}" for i in range(remaining))
    return "\n".join(lines) + "\n"


def init_repo(root, files, *, exceptions=None):
    scripts_dir = root / "scripts"
    scripts_dir.mkdir(exist_ok=True)
    shutil.copy2(FILE_SIZE_SH, scripts_dir / "file-size.sh")
    shutil.copy2(FOLDER_SHAPE_SH, scripts_dir / "folder-shape.sh")
    if exceptions is not None:
        (scripts_dir / "file-size-exceptions.txt").write_bytes(exceptions.encode("utf-8"))
    for rel, content in files.items():
        path = root / rel
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(content.encode("utf-8"))
    subprocess.run(["git", "init", "-q"], cwd=str(root), check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    if files:
        subprocess.run(
            ["git", "-c", "core.autocrlf=false", "add", "--", *files.keys()],
            cwd=str(root),
            check=True,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
        )


def run_file_size_in_repo(root, args=()):
    bash = find_bash()
    if bash is None:
        raise unittest.SkipTest("bash not available on this host")
    env = os.environ.copy()
    env.pop("GITHUB_ACTIONS", None)
    if os.name == "nt":
        env["PATH"] = f"{Path(bash).parent}{os.pathsep}{env.get('PATH', '')}"
    return subprocess.run(
        [bash, "scripts/file-size.sh", *args],
        cwd=str(root),
        env=env,
        capture_output=True,
        text=True,
        encoding="utf-8",
        check=False,
    )


def run_file_size(files, *, args=(), exceptions=None):
    if find_bash() is None:
        raise unittest.SkipTest("bash not available on this host")
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        init_repo(root, files, exceptions=exceptions)
        return run_file_size_in_repo(root, args=args)


class FileSizeTests(unittest.TestCase):
    def _assert_each_counts_exact_prod(self, cases, expected_prod=SOFT_LIMIT + 1, *, after_blank=False):
        files = {
            f"crates/case{i}/src/lib.rs": snippet + prod_block(expected_prod, after_blank=after_blank)
            for i, (_label, snippet) in enumerate(cases)
        }
        proc = run_file_size(files)
        self.assertEqual(proc.returncode, 0, f"stdout:\n{proc.stdout}\nstderr:\n{proc.stderr}")
        out_lines = proc.stdout.splitlines()
        for i, (label, _snippet) in enumerate(cases):
            rel = f"crates/case{i}/src/lib.rs"
            expected_line = f"{expected_prod:6d}  warn   {rel}"
            with self.subTest(case=label):
                self.assertIn(expected_line, out_lines, proc.stdout)
        self.assertIn(
            f"over {SOFT_LIMIT}: {len(cases)}, over 1500: 0, errors: 0, warnings: {len(cases)}",
            out_lines,
            proc.stdout,
        )

    def test_separate_and_inline_fn_match_at_soft_limit(self):
        separate = "#[cfg(test)]\nfn test_helper() {}\n"
        inline = "#[cfg(test)] fn test_helper() {}\n"
        for total in (SOFT_LIMIT, SOFT_LIMIT + 1):
            with self.subTest(prod_lines=total):
                body = prod_block(total, after_blank=True)
                sep_proc = run_file_size({"crates/demo/src/lib.rs": separate + body})
                inl_proc = run_file_size({"crates/demo/src/lib.rs": inline + body})
                self.assertEqual(sep_proc.returncode, 0, sep_proc.stderr)
                self.assertEqual(inl_proc.returncode, 0, inl_proc.stderr)
                self.assertEqual(inl_proc.stdout, sep_proc.stdout)
                if total == SOFT_LIMIT:
                    self.assertIn(f"over {SOFT_LIMIT}: 0, over 1500: 0, errors: 0, warnings: 0", inl_proc.stdout)
                else:
                    self.assertIn(f"{total:6d}  warn   crates/demo/src/lib.rs", inl_proc.stdout)

    def test_inline_single_line_fn_variants(self):
        self._assert_each_counts_exact_prod([
            ("space", "#[cfg(test)] fn helper() {}\n"),
            ("no_space", "#[cfg(test)]fn helper() {}\n"),
            ("indented", "    #[cfg(test)] pub(crate) fn helper() {}\n"),
            ("tab_indented", "\t#[cfg(test)]\tfn helper() { let _ = 1; }\n"),
            ("inline_block", "    #[cfg(test)] { let _ = 1; }\n"),
            ("two_inline_items", "#[cfg(test)] fn a() {} #[cfg(test)] fn b() {}\n"),
        ])

    def test_inline_semicolon_items(self):
        self._assert_each_counts_exact_prod([
            ("use_simple", "#[cfg(test)] use foo::bar;\n"),
            ("use_grouped", "#[cfg(test)] use foo::{a, b};\n"),
            ("const_int", "#[cfg(test)] const X: usize = 1;\n"),
            ("const_brace_str", '#[cfg(test)] const S: &str = "a{b";\n'),
            ("const_brace_char", "#[cfg(test)] const C: char = '{';\n"),
            ("mod_decl", "#[cfg(test)] mod tests;\n"),
            ("path_mod_decl", '#[cfg(test)] #[path = "sub_tests.rs"] mod sub_tests;\n'),
            ("use_with_comment", "#[cfg(test)] use foo::bar; // trailing comment\n"),
            ("stacked_use", "#[cfg(test)] #[allow(unused_imports)] use foo::bar;\n"),
        ])

    def test_inline_multiline_items(self):
        self._assert_each_counts_exact_prod([
            (
                "fn_body_with_semicolons",
                "#[cfg(test)] fn helper() {\n    let a = 1;\n    let b = 2;\n    let _ = a + b;\n}\n",
            ),
            (
                "mod_nested_braces",
                "#[cfg(test)] mod tests {\n    fn inner() {}\n    fn other() {\n        inner();\n    }\n}\n",
            ),
            (
                "fn_with_attr_and_close_brace_str",
                '#[cfg(test)] #[inline] fn helper() {\n    let _ = "}";\n    let _ = 1;\n}\n',
            ),
            (
                "multiline_grouped_use",
                "#[cfg(test)] use foo::{\n    a,\n    b,\n};\n",
            ),
        ])

    def test_stacked_attributes_and_comments_wait_for_item(self):
        self._assert_each_counts_exact_prod([
            ("stacked_then_fn", "#[cfg(test)] #[allow(dead_code)]\nfn helper() {}\n"),
            (
                "stacked_cfg_attr_then_multiline_fn",
                "#[cfg(test)] #[cfg_attr(all(test, unix), allow(dead_code))]\nfn helper() {\n    let _ = 1;\n}\n",
            ),
            ("stacked_inline_fn", "#[cfg(test)] #[inline] #[allow(dead_code)] fn helper() {}\n"),
            ("attr_with_bracket_and_brace_in_str", '#[cfg(test)] #[doc = "a ] b { c"] fn helper() {}\n'),
            ("attr_with_nested_brackets", "#[cfg(test)] #[doc = concat!(a[0])] fn helper() {}\n"),
            ("stacked_with_comment_brace", "#[cfg(test)] #[allow(dead_code)] // {\nfn helper() {}\n"),
            ("comment_brace_and_doc_and_blank", "#[cfg(test)] // { not an item;\n/// doc comment\n\nfn helper() {}\n"),
            ("separate_then_inline_attr_fn", "#[cfg(test)]\n#[inline] pub fn helper() {}\n"),
            ("separate_mod", "#[cfg(test)]\nmod tests {\n    fn inner() {}\n}\n"),
            ("separate_use", "#[cfg(test)]\nuse foo::bar;\n"),
            ("separate_allow_then_fn", "#[cfg(test)]\n#[allow(dead_code)]\nfn helper() {}\n"),
            ("inline_multiline_attr", "#[cfg(test)] #[allow(\n    dead_code,\n)]\nfn helper() {}\n"),
        ])

    def test_inline_multiline_signature(self):
        self._assert_each_counts_exact_prod([
            (
                "params_across_lines",
                "#[cfg(test)] fn helper(\n    x: i32,\n    y: i32,\n) {\n    let _ = x + y;\n}\n",
            ),
            (
                "param_comment_with_brace",
                "#[cfg(test)] fn helper(\n    x: i32, // {\n) {\n    let _ = x;\n}\n",
            ),
            (
                "where_clause",
                "#[cfg(test)] #[inline] pub fn helper<T>(\n    x: T,\n)\nwhere\n    T: Copy,\n{\n    let _ = x;\n}\n",
            ),
        ])

    def test_inline_braces_in_literals_and_comments(self):
        self._assert_each_counts_exact_prod([
            ("str_with_braces_and_slashes", '#[cfg(test)] fn helper() -> &str { "{ // }" } // note\n'),
            ("escaped_quote_and_brace", '#[cfg(test)] fn helper() -> &str { "a\\"b{c" }\n'),
            ("char_literal_brace", "#[cfg(test)] fn helper() -> char { '{' }\n"),
        ])

    def test_unmatched_cfg_variants_and_comments_still_counted(self):
        files = {
            "crates/case0/src/lib.rs": '#[cfg(all(test, feature = "x"))]\nfn helper() {}\n' + prod_block(SOFT_LIMIT - 1),
            "crates/case1/src/lib.rs": "// #[cfg(test)] fn commented() {}\n" + prod_block(SOFT_LIMIT),
        }
        proc = run_file_size(files)
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertIn(f"{SOFT_LIMIT + 1:6d}  warn   crates/case0/src/lib.rs", proc.stdout)
        self.assertIn(f"{SOFT_LIMIT + 1:6d}  warn   crates/case1/src/lib.rs", proc.stdout)

    def test_inline_multiline_mod_exceeding_test_cap_warns(self):
        test_mod = "#[cfg(test)] mod tests {\n" + ("    fn t() {}\n" * 1000) + "}\n"
        proc = run_file_size({"crates/demo/src/lib.rs": test_mod + "fn prod() {}\n"})
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertIn("  1002  tests  crates/demo/src/lib.rs", proc.stdout)
        self.assertIn(f"over {SOFT_LIMIT}: 0, over 1500: 0, errors: 0, warnings: 1", proc.stdout)

    def test_oversized_file_with_spaces_in_path_errors(self):
        proc = run_file_size({"crates/demo/src/large file.rs": prod_block(HARD_LIMIT + 1)})
        self.assertEqual(proc.returncode, 1, f"stdout:\n{proc.stdout}\nstderr:\n{proc.stderr}")
        self.assertEqual(proc.stderr, "")
        lines = proc.stdout.splitlines()
        self.assertIn(f"  {HARD_LIMIT + 1}  ERROR  crates/demo/src/large file.rs (limit {HARD_LIMIT})", lines)
        self.assertIn(f"over {SOFT_LIMIT}: 1, over {HARD_LIMIT}: 1, errors: 1, warnings: 0", lines)

    def test_spaces_in_dirs_filenames_and_test_files(self):
        inline_test_mod = "#[cfg(test)] mod tests {\n" + ("    fn t() {}\n" * 1000) + "}\n"
        proc = run_file_size({
            "crates/my crate/src/soft  warn.rs": prod_block(SOFT_LIMIT + 1),
            "crates/my crate/src/file 2000.rs": prod_block(HARD_LIMIT + 1),
            "crates/my crate/tests/big test.rs": "fn t() {}\n" * 1001,
            "crates/my crate/src/inline test.rs": inline_test_mod + "fn prod() {}\n",
        })
        self.assertEqual(proc.returncode, 1, f"stdout:\n{proc.stdout}\nstderr:\n{proc.stderr}")
        self.assertEqual(proc.stderr, "")
        lines = proc.stdout.splitlines()
        self.assertIn(f"  {HARD_LIMIT + 1}  ERROR  crates/my crate/src/file 2000.rs (limit {HARD_LIMIT})", lines)
        self.assertIn(f"   {SOFT_LIMIT + 1}  warn   crates/my crate/src/soft  warn.rs", lines)
        self.assertIn("  1001  tests  crates/my crate/tests/big test.rs", lines)
        self.assertIn("  1002  tests  crates/my crate/src/inline test.rs", lines)
        self.assertIn(f"over {SOFT_LIMIT}: 2, over {HARD_LIMIT}: 1, errors: 1, warnings: 3", lines)

    def test_exceptions_lookup_for_paths_with_spaces_and_legacy_entries(self):
        exceptions = (
            "# <path> <ceiling>\r\n"
            "\r\n"
            "crates/demo/src/plain.rs 1505\r\n"
            "crates/my crate/src/large file.rs 1505\n"
            "crates/my crate/src/tab file.rs\t1505\n"
            "crates/my crate/src/file 2000.rs 1501\n"
        )
        proc = run_file_size(
            {
                "crates/demo/src/plain.rs": prod_block(1502),
                "crates/my crate/src/large file.rs": prod_block(1502),
                "crates/my crate/src/tab file.rs": prod_block(1502),
                "crates/my crate/src/file 2000.rs": prod_block(1502),
            },
            exceptions=exceptions,
        )
        self.assertEqual(proc.returncode, 1, f"stdout:\n{proc.stdout}\nstderr:\n{proc.stderr}")
        self.assertEqual(proc.stderr, "")
        lines = proc.stdout.splitlines()
        self.assertIn("  1502  warn   crates/demo/src/plain.rs (exception, ceiling 1505)", lines)
        self.assertIn("  1502  warn   crates/my crate/src/large file.rs (exception, ceiling 1505)", lines)
        self.assertIn("  1502  warn   crates/my crate/src/tab file.rs (exception, ceiling 1505)", lines)
        self.assertIn("  1502  ERROR  crates/my crate/src/file 2000.rs (limit 1501)", lines)
        self.assertIn(f"over {SOFT_LIMIT}: 4, over {HARD_LIMIT}: 4, errors: 1, warnings: 3", lines)

    def test_update_exceptions_handles_paths_with_spaces(self):
        if find_bash() is None:
            self.skipTest("bash not available on this host")
        plain = "crates/demo/src/plain.rs"
        spaced = "crates/my crate/src/large file.rs"
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            init_repo(root, {plain: prod_block(1503), spaced: prod_block(1505)})

            # Without --allow-raise, new oversized files are not added.
            proc = run_file_size_in_repo(root, args=("--update-exceptions",))
            self.assertEqual(proc.returncode, 0, proc.stderr)
            self.assertIn(f"not listing new oversized file {spaced} (1505)", proc.stderr)
            exc_path = root / "scripts" / "file-size-exceptions.txt"
            entries = [l for l in exc_path.read_text(encoding="utf-8").splitlines() if l and not l.startswith("#")]
            self.assertEqual(entries, [])

            # With --allow-raise, both plain and space-containing paths are recorded.
            proc = run_file_size_in_repo(root, args=("--update-exceptions", "--allow-raise"))
            self.assertEqual(proc.returncode, 0, proc.stderr)
            self.assertEqual(proc.stderr, "")
            entries = [l for l in exc_path.read_text(encoding="utf-8").splitlines() if l and not l.startswith("#")]
            self.assertEqual(entries, [f"{plain} 1503", f"{spaced} 1505"])

            # Subsequent check respects both ceilings and exits 0.
            proc = run_file_size_in_repo(root)
            self.assertEqual(proc.returncode, 0, f"stdout:\n{proc.stdout}\nstderr:\n{proc.stderr}")
            self.assertEqual(proc.stderr, "")
            lines = proc.stdout.splitlines()
            self.assertIn(f"  1503  warn   {plain} (exception, ceiling 1503)", lines)
            self.assertIn(f"  1505  warn   {spaced} (exception, ceiling 1505)", lines)

            # Growing the spaced file keeps its ceiling at 1505 on refresh without --allow-raise.
            (root / spaced).write_bytes(prod_block(1508).encode("utf-8"))
            proc = run_file_size_in_repo(root, args=("--update-exceptions",))
            self.assertEqual(proc.returncode, 0, proc.stderr)
            entries = [l for l in exc_path.read_text(encoding="utf-8").splitlines() if l and not l.startswith("#")]
            self.assertEqual(entries, [f"{plain} 1503", f"{spaced} 1505"])

            proc = run_file_size_in_repo(root)
            self.assertEqual(proc.returncode, 1, proc.stdout)
            self.assertIn(f"  1508  ERROR  {spaced} (limit 1505)", proc.stdout.splitlines())

            # Shrinking the spaced file lowers its ceiling on refresh.
            (root / spaced).write_bytes(prod_block(1502).encode("utf-8"))
            proc = run_file_size_in_repo(root, args=("--update-exceptions",))
            self.assertEqual(proc.returncode, 0, proc.stderr)
            entries = [l for l in exc_path.read_text(encoding="utf-8").splitlines() if l and not l.startswith("#")]
            self.assertEqual(entries, [f"{plain} 1503", f"{spaced} 1502"])

            proc = run_file_size_in_repo(root)
            self.assertEqual(proc.returncode, 0, proc.stdout)
            self.assertIn(f"  1502  warn   {spaced} (exception, ceiling 1502)", proc.stdout.splitlines())

    def test_empty_repo_with_no_rust_files_succeeds(self):
        proc = run_file_size({"crates/demo/README.md": "hello\n"})
        self.assertEqual(proc.returncode, 0, f"stdout:\n{proc.stdout}\nstderr:\n{proc.stderr}")
        self.assertEqual(proc.stderr, "")
        self.assertIn(
            f"over {SOFT_LIMIT}: 0, over {HARD_LIMIT}: 0, errors: 0, warnings: 0",
            proc.stdout.splitlines(),
        )

    @unittest.skipIf(os.name == "nt", "Windows forbids literal tabs in filenames")
    def test_oversized_file_with_literal_tab_in_path_errors(self):
        if find_bash() is None:
            self.skipTest("bash not available on this host")
        rel = "crates/demo/src/big\tfile.rs"
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            init_repo(root, {rel: prod_block(HARD_LIMIT + 1)})
            proc = run_file_size_in_repo(root)
            self.assertEqual(proc.returncode, 1, f"stdout:\n{proc.stdout}\nstderr:\n{proc.stderr}")
            self.assertEqual(proc.stderr, "")
            lines = proc.stdout.splitlines()
            self.assertIn(f"  {HARD_LIMIT + 1}  ERROR  {rel} (limit {HARD_LIMIT})", lines)
            self.assertIn(f"over {SOFT_LIMIT}: 1, over {HARD_LIMIT}: 1, errors: 1, warnings: 0", lines)

            proc = run_file_size_in_repo(root, args=("--update-exceptions", "--allow-raise"))
            self.assertEqual(proc.returncode, 0, proc.stderr)
            self.assertEqual(proc.stderr, "")
            exc_path = root / "scripts" / "file-size-exceptions.txt"
            entries = [l for l in exc_path.read_text(encoding="utf-8").splitlines() if l and not l.startswith("#")]
            self.assertEqual(entries, [f"{rel} {HARD_LIMIT + 1}"])

            proc = run_file_size_in_repo(root)
            self.assertEqual(proc.returncode, 0, f"stdout:\n{proc.stdout}\nstderr:\n{proc.stderr}")
            self.assertEqual(proc.stderr, "")
            self.assertIn(
                f"  {HARD_LIMIT + 1}  warn   {rel} (exception, ceiling {HARD_LIMIT + 1})",
                proc.stdout.splitlines(),
            )


if __name__ == "__main__":
    unittest.main()
