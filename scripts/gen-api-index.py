#!/usr/bin/env python3
"""Generate and verify docs/api-index.md (and with `--kit`, docs/kit-api-index.md) without cargo.

Default mode parses explicit `pub fn` items and declarative builder/setter/handler/forwarder
macros on `El`, `Cx`, `Tx`, `App`, and `AppSpec` (plus `pub` fields on `AppSpec`),
including enclosing `#[cfg(...)]` feature/platform gates.
`--kit` snapshots explicit `pub` declarations and crate-root `pub use` re-exports across
`crates/rune-headless/src` and `crates/rune-kit-core/src` into `docs/kit-api-index.md`.
"""

from __future__ import annotations

import argparse
import json
import posixpath
import re
import sys
from pathlib import Path
from typing import NamedTuple

TARGET_TYPES = ("El", "Cx", "Tx", "App", "AppSpec")
KIT_CRATES = ("rune-headless", "rune-kit-core")
FULL_RUNTIME_CFG = 'feature = "full-runtime"'
TARGET_SET = frozenset(TARGET_TYPES)
KNOWN_MACROS = frozenset({
    "app_setters", "canvas_handlers", "cx_core_forwarders",
    "el_cold_setters", "el_handler_setters", "el_setter_pairs",
    "live_binding_setters",
})
TEST_FILE_RE = re.compile(r"(^|/)(tests?\.rs|.*_tests?\.rs|tests/)")
RAW_STR_RE = re.compile(r'(?:[bc])?r(#*)"')

A11Y_JSON_SCHEMA = 1

# Structured accessibility semantics for `El` builder methods emitted by `--json`.
EL_A11Y_SEMANTICS: dict[str, dict[str, object]] = {
    "label": {"sets_name": True},
    "set_label": {"sets_name": True},
    "label_static": {"sets_name": True},
    "labelled_by": {"sets_name": True},
    "help": {"sets_name_fallback": True},
    "set_help": {"sets_name_fallback": True},
    "placeholder": {"sets_name_fallback": True},
    "description": {"sets_description": True},
    "described_by": {"sets_description": True},
    "role": {"sets_role": True, "role_from_arg": 0},
    "set_role": {"sets_role": True, "role_from_arg": 0},
    "href": {"sets_role": True, "role": "link", "pressable": True},
    "focusable": {"sets_focusable": True, "focusable_from_arg": 0},
    "tab_index": {"sets_focusable": True},
    "tab_always": {"sets_focusable": True},
    "on_press": {"pressable": True, "default_role": "button"},
    "set_on_press": {"pressable": True, "default_role": "button"},
    "chain_on_press": {"pressable": True, "default_role": "button"},
    "on_background_press": {"pressable": True},
    "chain_on_background_press": {"pressable": True},
    "on_double_press": {"pressable": True},
    "on_secondary_press": {"pressable": True},
    "on_long_press": {"pressable": True},
    "a11y_hidden": {"hides": True},
    "hidden": {"hides_from_arg": 0},
    "set_hidden": {"hides_from_arg": 0},
    "inert": {"inert": True},
    "disabled": {"disables_from_arg": 0},
    "aria_disabled": {"disables_from_arg": 0},
    "controls": {"sets_controls": True},
    "active_descendant": {"sets_active_descendant": True},
    "live_region": {"sets_live_region": True},
    "modal": {"modal": True},
    "a11y_modal": {"modal": True},
    "checked": {"sets_state": True},
    "checked_mixed": {"sets_state": True},
    "expanded": {"sets_state": True},
    "a11y_selected": {"sets_state": True},
    "a11y_value": {"sets_state": True},
}

# Naming and role metadata for `rune-kit-core` / `rune-headless` components emitted by `--json`.
KIT_A11Y_COMPONENTS: dict[str, dict[str, object]] = {
    "Button": {"role": "button", "name_arg": 0, "name_methods": ["label", "help"], "self_named": False},
    "IconButton": {"role": "button", "name_arg": None, "name_methods": ["label", "help"], "self_named": False},
    "CopyButton": {"role": "button", "name_arg": None, "name_methods": ["label", "help"], "self_named": True},
    "Checkbox": {"role": "checkbox", "name_arg": None, "name_methods": ["label"], "self_named": False},
    "Switch": {"role": "switch", "name_arg": None, "name_methods": ["label"], "self_named": False},
    "Link": {"role": "link", "name_arg": 0, "name_methods": ["label"], "self_named": False},
    "MenuItem": {"role": "menuitem", "name_arg": 0, "name_methods": ["a11y_label", "help"], "self_named": False},
    "Dialog": {"role": "dialog", "name_arg": 1, "name_methods": ["label", "title"], "self_named": False},
    "Disclosure": {"role": "button", "name_arg": None, "name_methods": ["label"], "self_named": False},
    "TextField": {"role": "textbox", "name_arg": 0, "name_methods": ["label", "placeholder"], "self_named": False},
    "TextInput": {"role": "textbox", "name_arg": None, "name_methods": ["label", "placeholder"], "self_named": False},
    "TextArea": {"role": "textbox", "name_arg": None, "name_methods": ["label", "placeholder"], "self_named": False},
    "Select": {"role": "combobox", "name_arg": None, "name_methods": ["label", "help", "placeholder"], "self_named": False},
    "Combobox": {"role": "combobox", "name_arg": None, "name_methods": ["label", "placeholder"], "self_named": False},
    "Slider": {"role": "slider", "name_arg": None, "name_methods": ["label"], "self_named": False},
    "Progress": {"role": "progressbar", "name_arg": None, "name_methods": ["label"], "self_named": False},
    "Spinner": {"role": "progressbar", "name_arg": None, "name_methods": ["label"], "self_named": True},
}
TOKEN_RE = re.compile(
    r"(?P<NL>\n)|(?P<WS>[ \t\r]+)|(?P<LCOMMENT>//[^\n]*)|(?P<BCOMMENT>/\*)"
    r'|(?P<RAWSTR>(?:[bc])?r\#*")|(?P<STR>(?:[bc])?"(?:\\.|[^"\\])*")'
    r"|(?P<CHAR>(?:b)?'(?:\\.|[^'\\\n])')|(?P<LIFETIME>'[A-Za-z_][A-Za-z0-9_]*)"
    r"|(?P<IDENT>(?:r\#)?[A-Za-z_][A-Za-z0-9_]*)"
    r"|(?P<NUM>[0-9][0-9A-Za-z_]*(?:\.(?!\.)[0-9A-Za-z_]*)?)"
    r"|(?P<PUNCT>\.\.=|::|->|=>|\.\.|<=|>=|==|!=|&&|\|\||.)",
    re.DOTALL,
)
PAIRS = {"(": ")", "[": "]", "{": "}", "<": ">"}


class Tok(NamedTuple):
    kind: str; text: str; line: int


class Meta(NamedTuple):
    docs: list[str]; hidden: bool; cfg_test: bool; cfgs: tuple[str, ...]; path: str | None
    non_exhaustive: bool = False; macro_export: bool = False


class KitEntry(NamedTuple):
    group: str; rank: int; name: str; text: str; rel_path: str; cfg: str = ""

    def format_line(self) -> str:
        tag = f" `[cfg({self.cfg})]`" if self.cfg else ""
        return f"- `{self.text}`{tag} [{self.rel_path}]"


class Entry(NamedTuple):
    owner: str; name: str; kind: str; signature: str; summary: str; rel_path: str; line: int; cfg: str = ""

    def format_line(self) -> str:
        head = f"{self.owner}.{self.name}{self.signature}" if self.kind == "field" else f"{self.owner}::{self.name}{self.signature}"
        tag = f" `[cfg({self.cfg})]`" if self.cfg else ""
        return f"- `{head}`{tag} — {self.summary} [{self.rel_path}:{self.line}]" if self.summary else f"- `{head}`{tag} [{self.rel_path}:{self.line}]"


def tokenize(src: str) -> list[Tok]:
    toks, n, pos, line = [], len(src), 0, 1
    while pos < n:
        m = TOKEN_RE.match(src, pos)
        assert m is not None
        kind, text, pos = m.lastgroup, m.group(), m.end()
        if kind == "NL": line += 1
        elif kind == "WS": continue
        elif kind == "LCOMMENT":
            if text.startswith("///") and not text.startswith("////"): toks.append(Tok("DOC", text[3:].strip(), line))
        elif kind == "BCOMMENT":
            start_line, depth, j = line, 1, pos
            is_doc = pos < n and src[pos] == "*" and not (pos + 1 < n and src[pos + 1] in ("*", "/"))
            while j < n and depth > 0:
                if src[j] == "\n": line += 1
                elif src[j : j + 2] == "/*": depth += 1; j += 1
                elif src[j : j + 2] == "*/": depth -= 1; j += 1
                j += 1
            if is_doc:
                cleaned = " ".join(l.strip().lstrip("*").strip() for l in src[pos + 1 : j - 2].splitlines()).strip()
                if cleaned: toks.append(Tok("DOC", cleaned, start_line))
            pos = j
        elif kind == "RAWSTR":
            start_line, rm = line, RAW_STR_RE.match(text)
            assert rm is not None
            close = '"' + rm.group(1)
            end_idx = src.find(close, pos)
            end_idx = n if end_idx == -1 else end_idx + len(close)
            lit = text + src[pos:end_idx]
            line += lit.count("\n")
            toks.append(Tok("STR", lit, start_line))
            pos = end_idx
        elif kind == "STR":
            toks.append(Tok("STR", text, line)); line += text.count("\n")
        else:
            assert kind is not None
            toks.append(Tok(kind, text, line))
    return toks


def find_matching(toks: list[Tok], open_idx: int) -> int:
    open_ch, close_ch = toks[open_idx].text, PAIRS[toks[open_idx].text]
    depth, i = 0, open_idx
    while i < len(toks):
        t = toks[i]
        if t.kind == "PUNCT":
            if t.text == open_ch: depth += 1
            elif t.text == close_ch:
                depth -= 1
                if depth == 0: return i
            elif open_ch == "<" and t.text in ("(", "[", "{"): i = find_matching(toks, i)
        i += 1
    return len(toks) - 1


def _is_shift_open(toks: list[Tok], i: int) -> bool:
    """Return True when `<<` at `i` is a shift operator rather than nested `<...>::` syntax."""
    if i + 1 >= len(toks) or toks[i + 1].kind != "PUNCT" or toks[i + 1].text != "<":
        return False
    j = i + 1
    while j + 1 < len(toks) and toks[j + 1].kind == "PUNCT" and toks[j + 1].text == "<":
        j += 1
    k, depth = j + 1, 1
    while k < len(toks) and depth > 0:
        tk = toks[k]
        if tk.kind == "PUNCT":
            if tk.text in ("(", "[", "{"):
                k = find_matching(toks, k)
            elif tk.text == "<":
                depth += 1
            elif tk.text == ">":
                depth -= 1
        k += 1
    return not (depth == 0 and k < len(toks) and toks[k].text == "::")


def _find_matching_angle(toks: list[Tok], open_idx: int) -> int | None:
    depth, i = 0, open_idx
    while i < len(toks):
        t = toks[i]
        if t.kind == "PUNCT":
            if t.text in ("(", "[", "{"):
                i = find_matching(toks, i)
            elif t.text == "<":
                if _is_shift_open(toks, i):
                    i += 2; continue
                depth += 1
            elif t.text == ">":
                depth -= 1
                if depth == 0:
                    return i
        i += 1
    return None


def split_top_commas(toks: list[Tok]) -> list[list[Tok]]:
    parts, cur, i = [], [], 0
    while i < len(toks):
        t = toks[i]
        if t.kind == "PUNCT" and t.text in ("(", "[", "{"):
            end = find_matching(toks, i); cur.extend(toks[i : end + 1]); i = end + 1
        elif t.kind == "PUNCT" and t.text == "<":
            if _is_shift_open(toks, i):
                cur.extend(toks[i : i + 2]); i += 2
            else:
                end = _find_matching_angle(toks, i)
                if end is not None:
                    cur.extend(toks[i : end + 1]); i = end + 1
                else:
                    cur.append(t); i += 1
        elif t.kind == "PUNCT" and t.text == ",":
            if cur: parts.append(cur); cur = []
            i += 1
        else: cur.append(t); i += 1
    if cur: parts.append(cur)
    return parts


def render_cfg_expr(body: list[Tok]) -> str:
    if len(body) >= 3 and body[0].text == "any" and body[1].text == "(" and find_matching(body, 1) == len(body) - 1:
        clauses = [c for c in split_top_commas(body[2:-1]) if not (len(c) == 1 and c[0].text == "test")]
        if not clauses: return "test"
        return render_cfg_expr(clauses[0]) if len(clauses) == 1 else f"any({', '.join(render_cfg_expr(c) for c in clauses)})"
    if len(body) >= 3 and body[0].text in ("all", "not") and body[1].text == "(" and find_matching(body, 1) == len(body) - 1:
        return f"{body[0].text}({', '.join(render_cfg_expr(c) for c in split_top_commas(body[2:-1]))})"
    return render_tokens(body)


def is_test_only_cfg(body: list[Tok]) -> bool:
    if len(body) == 1 and body[0].kind == "IDENT" and body[0].text == "test": return True
    if len(body) >= 3 and body[0].text == "all" and body[1].text == "(":
        return any(len(c) == 1 and c[0].text == "test" for c in split_top_commas(body[2 : find_matching(body, 1)]))
    return False


def unquote(s: str) -> str:
    return s[1:-1].replace('\\"', '"').replace("\\n", " ") if s.startswith('"') else s


def collect_meta(toks: list[Tok], i: int) -> tuple[int, Meta]:
    docs, cfgs, hidden, cfg_test, path_attr, n = [], [], False, False, None, len(toks)
    non_exhaustive, macro_export = False, False
    while i < n:
        if toks[i].kind == "DOC": docs.append(toks[i].text); i += 1
        elif toks[i].text == "#" and i + 1 < n and toks[i + 1].text == "[":
            end = find_matching(toks, i + 1)
            inner = toks[i + 2 : end]
            if len(inner) >= 4 and inner[0].text == "doc" and inner[1].text == "(":
                hidden = hidden or any(t.kind == "IDENT" and t.text == "hidden" for t in inner[2 : find_matching(inner, 1)])
            elif len(inner) >= 3 and inner[0].text == "doc" and inner[1].text == "=" and inner[2].kind == "STR":
                docs.append(unquote(inner[2].text))
            elif len(inner) >= 3 and inner[0].text == "path" and inner[1].text == "=" and inner[2].kind == "STR":
                path_attr = unquote(inner[2].text)
            elif len(inner) == 1 and inner[0].kind == "IDENT" and inner[0].text == "non_exhaustive":
                non_exhaustive = True
            elif len(inner) >= 1 and inner[0].kind == "IDENT" and inner[0].text == "macro_export":
                macro_export = True
            elif len(inner) >= 4 and inner[0].text == "cfg" and inner[1].text == "(":
                body = inner[2 : find_matching(inner, 1)]
                if is_test_only_cfg(body): cfg_test = True
                else:
                    expr = render_cfg_expr(body)
                    if expr and expr != "test" and expr not in cfgs: cfgs.append(expr)
            i = end + 1
        elif toks[i].text == "#" and i + 2 < n and toks[i + 1].text == "!" and toks[i + 2].text == "[":
            i = find_matching(toks, i + 2) + 1
        else: break
    return i, Meta(docs, hidden, cfg_test, tuple(cfgs), path_attr, non_exhaustive, macro_export)


def combine_cfgs(*groups: tuple[str, ...]) -> tuple[str, ...]:
    return tuple(dict.fromkeys(c for g in groups for c in g if c))


def format_cfg(cfgs: tuple[str, ...]) -> str:
    return "" if not cfgs else (cfgs[0] if len(cfgs) == 1 else f"all({', '.join(cfgs)})")


def split_cfg_args(expr: str) -> list[str]:
    parts, cur, depth = [], [], 0
    for ch in expr:
        if ch == "(": depth += 1; cur.append(ch)
        elif ch == ")": depth -= 1; cur.append(ch)
        elif ch == "," and depth == 0: parts.append("".join(cur).strip()); cur = []
        else: cur.append(ch)
    if cur: parts.append("".join(cur).strip())
    return parts


def merge_arm_cfgs(arm_cfgs: list[str]) -> str:
    if any(c == "" for c in arm_cfgs): return ""
    uniq = list(dict.fromkeys(arm_cfgs))
    if len(uniq) == 1: return uniq[0]
    pos, neg_sets = set(), []
    for c in uniq:
        if c.startswith("any(") and c.endswith(")"): pos.update(split_cfg_args(c[4:-1]))
        elif c.startswith("not(") and c.endswith(")"):
            inner = c[4:-1].strip()
            neg_sets.append(set(split_cfg_args(inner[4:-1])) if inner.startswith("any(") and inner.endswith(")") else {inner})
        elif c.startswith("all(") and c.endswith(")"):
            args = split_cfg_args(c[4:-1])
            if args and all(a.startswith("not(") and a.endswith(")") for a in args): neg_sets.append({a[4:-1].strip() for a in args})
            else: pos.add(c)
        else: pos.add(c)
    return "" if any(ns and ns <= pos for ns in neg_sets) else f"any({', '.join(uniq)})"


def render_tokens(toks: list[Tok]) -> str:
    out, prev = [], None
    for tok in toks:
        if tok.kind == "DOC": continue
        t = tok.text
        if prev is not None:
            p = prev.text
            no_space = (
                t in (",", ";", ")", "]", "}", ":", "::", ".", ">") or p in ("(", "[", "{", "::", ".", "<")
                or (t == "<" and prev.kind == "IDENT" and p not in ("impl", "dyn", "where"))
                or (p == "&" and (tok.kind in ("IDENT", "LIFETIME") or t in ("[", "(", "mut")))
                or (prev.kind == "LIFETIME" and t in (">", ",", ")", "]")) or (p == "!" and t in ("(", "[", "{"))
                or (t == "(" and prev.kind == "IDENT" and p in ("Fn", "FnMut", "FnOnce", "fn", "any", "all", "not"))
                or (t == "!" and prev.kind == "IDENT") or (p == "*" and t in ("const", "mut"))
            )
            if not no_space: out.append(" ")
        out.append(t); prev = tok
    text = re.sub(r"\bcrate::(?:[a-z_][a-z0-9_]*::)*", "", "".join(out))
    text = re.sub(r"\b(?:std|core)::(?:rc|sync|cell|path|collections|ops|time|borrow|fmt)::", "", text)
    return re.sub(r"\s+", " ", text).strip()


def clean_params(param_toks: list[Tok], prepend_self: str | None = None) -> str:
    rendered = re.sub(r"^mut\s+self\b", "self", re.sub(r",\s*$", "", render_tokens(param_toks)))
    return f"({prepend_self}, {rendered})" if (prepend_self and rendered) else (f"({prepend_self})" if prepend_self else f"({rendered})")


def extract_summary(doc_lines: list[str]) -> str:
    para: list[str] = []
    for raw in doc_lines:
        s = raw.strip()
        if not s:
            if para: break
            continue
        if s.startswith(("```", "# ")): break
        para.append(s)
    if not para: return ""
    text = re.sub(r"\[(`[^`]+`)\]\((?:[^()]+|\([^()]*\))*\)", r"\1", " ".join(para))
    text = re.sub(r"\[([^\]]+)\]\((?:[^()]+|\([^()]*\))*\)", r"\1", text)
    text = re.sub(r"\s+", " ", re.sub(r"\[(`[^`]+`)\]", r"\1", text)).strip()
    in_code, paren, sent = False, 0, text
    for i, ch in enumerate(text):
        if ch == "`": in_code = not in_code
        elif not in_code:
            if ch == "(": paren += 1
            elif ch == ")" and paren > 0: paren -= 1
            elif ch == "." and paren == 0 and (i + 1 == len(text) or text[i + 1] == " "):
                pref = text[max(0, i - 4) : i + 1].lower()
                if any(pref.endswith(ab) for ab in ("e.g.", "i.e.", "vs.", "etc.")): continue
                if i > 0 and text[i - 1].isdigit() and i + 1 < len(text) and text[i + 1].isdigit(): continue
                sent = text[: i + 1]; break
    if len(sent) > 180:
        cut = sent[:177].rsplit(" ", 1)[0]
        if cut.count("`") % 2 == 1: cut = cut[: cut.rfind("`")]
        sent = cut.rstrip(" ,;:-([") + "…"
    return sent


def skip_to(toks: list[Tok], i: int, end: int, stop_on_brace: bool) -> int:
    while i < end:
        t = toks[i]
        if t.kind == "PUNCT":
            if t.text in ("(", "["): i = find_matching(toks, i) + 1; continue
            if t.text == "{":
                next_i = find_matching(toks, i) + 1
                if stop_on_brace: return next_i
                i = next_i; continue
            if t.text == ";": return i + 1
        i += 1
    return end


def is_plain_pub(toks: list[Tok], i: int) -> tuple[bool, int]:
    if i >= len(toks) or toks[i].kind != "IDENT" or toks[i].text != "pub": return False, i
    return (False, find_matching(toks, i + 1) + 1) if (i + 1 < len(toks) and toks[i + 1].text == "(") else (True, i + 1)


def collect_clause(toks: list[Tok], j: int, stops: tuple[str, ...]) -> tuple[list[Tok], int]:
    out, n = [], len(toks)
    while j < n and toks[j].text not in stops:
        if toks[j].kind == "PUNCT" and toks[j].text in ("(", "[", "<"):
            b_end = find_matching(toks, j); out.extend(toks[j : b_end + 1]); j = b_end + 1
        else: out.append(toks[j]); j += 1
    return out, j


def parse_impl_target(toks: list[Tok], i: int, targets: frozenset[str] | None = TARGET_SET) -> tuple[str | None, int]:
    n, j = len(toks), i + 1
    if j < n and toks[j].text == "<": j = find_matching(toks, j) + 1
    head_start, brace_idx, has_for = j, -1, False
    while j < n:
        t = toks[j]
        if t.kind == "PUNCT" and t.text in ("<", "(", "["): j = find_matching(toks, j) + 1; continue
        if t.kind == "IDENT" and t.text == "for": has_for = True
        elif t.text in ("{", ";"): brace_idx = j if t.text == "{" else -1; break
        j += 1
    if brace_idx == -1 or has_for: return None, brace_idx if brace_idx != -1 else j
    k, last_ident = head_start, None
    while k < brace_idx and toks[k].text not in ("where", "<"):
        if toks[k].kind == "IDENT": last_ident = toks[k].text
        elif toks[k].text != "::": return None, brace_idx
        k += 1
    return (last_ident if (targets is None or last_ident in targets) else None), brace_idx


def parse_fn_item(
    toks: list[Tok], i: int, owner: str, rel: str, meta: Meta, env_cfgs: tuple[str, ...]
) -> tuple[Entry | None, int]:
    n = len(toks)
    pub, j = is_plain_pub(toks, i)
    while j < n and toks[j].kind == "IDENT" and toks[j].text in ("const", "async", "unsafe", "extern"):
        j += 2 if toks[j].text == "extern" and j + 1 < n and toks[j + 1].kind == "STR" else 1
    if j + 1 >= n or toks[j].text != "fn" or toks[j + 1].kind != "IDENT": return None, skip_to(toks, i, n, True)
    name, fn_line, j, gen_str = toks[j + 1].text, toks[j + 1].line, j + 2, ""
    if j < n and toks[j].text == "<":
        g_end = find_matching(toks, j); gen_str, j = render_tokens(toks[j : g_end + 1]), g_end + 1
    if j >= n or toks[j].text != "(": return None, skip_to(toks, i, n, True)
    p_end = find_matching(toks, j)
    params_str, j, ret_toks, where_toks = clean_params(toks[j + 1 : p_end]), p_end + 1, [], []
    if j < n and toks[j].text == "->": ret_toks, j = collect_clause(toks, j + 1, ("{", ";", "where"))
    if j < n and toks[j].kind == "IDENT" and toks[j].text == "where": where_toks, j = collect_clause(toks, j, ("{", ";"))
    next_i = skip_to(toks, j, n, True)
    if not pub or meta.hidden or meta.cfg_test: return None, next_i
    ret_str = render_tokens(ret_toks)
    sig = f"{gen_str}{params_str}" + (f" -> {ret_str}" if ret_str and ret_str != "()" else "")
    if where_toks: sig += " " + re.sub(r",\s*$", "", render_tokens(where_toks))
    return Entry(owner, name, "fn", sig, extract_summary(meta.docs), rel, fn_line, format_cfg(combine_cfgs(env_cfgs, meta.cfgs))), next_i


def parse_struct_fields(
    toks: list[Tok], brace_idx: int, owner: str, rel: str, env_cfgs: tuple[str, ...]
) -> tuple[list[Entry], int]:
    end, entries, i = find_matching(toks, brace_idx), [], brace_idx + 1
    while i < end:
        i, m = collect_meta(toks, i)
        if i >= end: break
        pub, j = is_plain_pub(toks, i)
        if j + 1 >= end or toks[j].kind != "IDENT" or toks[j + 1].text != ":": i = j + 1; continue
        name, f_line = toks[j].text, toks[j].line
        ty_toks, j = collect_clause(toks, j + 2, (",", "}"))
        i = j + 1 if j < end and toks[j].text == "," else j
        if pub and not m.hidden and not m.cfg_test:
            entries.append(Entry(owner, name, "field", f": {render_tokens(ty_toks)}", extract_summary(m.docs), rel, f_line, format_cfg(combine_cfgs(env_cfgs, m.cfgs))))
    return entries, end + 1


def parse_macro(name: str, body: list[Tok], owner: str, rel: str, env_cfgs: tuple[str, ...]) -> list[Entry]:
    entries, n, i = [], len(body), 0
    def emit(fn_name: str, sig: str, m: Meta, line: int, default_sum: str = "") -> None:
        if not m.hidden and not m.cfg_test:
            entries.append(Entry(owner, fn_name, "fn", sig, extract_summary(m.docs) or default_sum, rel, line, format_cfg(combine_cfgs(env_cfgs, m.cfgs))))
    if name == "app_setters" and n >= 2 and body[0].text == "@":
        mode, i = body[1].text, 2
        while i < n:
            i, m = collect_meta(body, i)
            if i >= n or body[i].kind != "IDENT": i = skip_to(body, i, n, False); continue
            fn_name, line, i = body[i].text, body[i].line, i + 1
            if mode == "flag": sig = "(self) -> Self"
            elif i < n and body[i].text == "(":
                p_end = find_matching(body, i); sig, i = f"{clean_params(body[i + 1 : p_end], 'self')} -> Self", p_end + 1
            else: i = skip_to(body, i, n, False); continue
            i = skip_to(body, i, n, False); emit(fn_name, sig, m, line)
    elif name == "el_setter_pairs":
        while i < n:
            i, m = collect_meta(body, i)
            if i >= n or body[i].text != "[": i = skip_to(body, i, n, False); continue
            i = find_matching(body, i) + 1
            if i + 1 >= n or body[i].kind != "IDENT" or body[i + 1].text != "/": i = skip_to(body, i, n, False); continue
            fn1, line1 = body[i].text, body[i].line
            i, sm = collect_meta(body, i + 2)
            if i + 1 >= n or body[i].kind != "IDENT" or body[i + 1].text != "(": i = skip_to(body, i, n, False); continue
            fn2, line2, p_end = body[i].text, body[i].line, find_matching(body, i + 1)
            p_toks, i = body[i + 2 : p_end], skip_to(body, p_end + 1, n, False)
            emit(fn1, f"{clean_params(p_toks, 'self')} -> Self", m, line1)
            emit(fn2, f"{clean_params(p_toks, '&mut self')} -> &mut Self", sm, line2, f"`El::{fn1}` in place.")
    elif name in ("el_cold_setters", "el_handler_setters"):
        while i < n:
            i, m = collect_meta(body, i)
            if i >= n or body[i].text != "[": i = skip_to(body, i, n, False); continue
            i = find_matching(body, i) + 1
            if i >= n or body[i].kind != "IDENT": i = skip_to(body, i, n, False); continue
            fn_name, line, gen, i = body[i].text, body[i].line, "", i + 1
            if i < n and body[i].text == "<":
                g_end = find_matching(body, i); gen, i = f"<{render_tokens(body[i + 1 : g_end])}: 'static>", g_end + 1
            if i >= n or body[i].text != "(": i = skip_to(body, i, n, False); continue
            p_end = find_matching(body, i)
            sig, i = f"{gen}{clean_params(body[i + 1 : p_end], 'self')} -> Self", skip_to(body, p_end + 1, n, False)
            emit(fn_name, sig, m, line)
    elif name == "live_binding_setters":
        while i < n:
            i, m = collect_meta(body, i)
            if i + 1 >= n or body[i].kind != "IDENT" or body[i + 1].text != "(": i = skip_to(body, i, n, False); continue
            fn_name, line, p_end = body[i].text, body[i].line, find_matching(body, i + 1)
            ty_toks, _ = collect_clause(body, i + 2, ("=>", ")"))
            i = skip_to(body, p_end + 1, n, False)
            emit(fn_name, f"(self, value: impl Into<Binding<{render_tokens(ty_toks)}>>) -> Self", m, line)
    elif name == "canvas_handlers":
        while i < n:
            i, m = collect_meta(body, i)
            if i + 1 >= n or body[i].kind != "IDENT" or body[i + 1].kind != "IDENT": i = skip_to(body, i, n, False); continue
            kind, fn_name, line, j = body[i].text, body[i + 1].text, body[i + 1].line, i + 2
            while j < n and body[j].text != ":": j += 1
            ev_toks, j = collect_clause(body, j + 1, (";",))
            i, ev = min(j + 1, n), render_tokens(ev_toks)
            sig = f"<S: 'static>(self, f: impl Fn(&mut S, {ev}, &mut Tx) -> bool + 'static) -> Self" if kind == "state" else f"(self, f: impl Fn({ev}, &mut Tx) -> bool + 'static) -> Self"
            emit(fn_name, sig, m, line)
    elif name == "cx_core_forwarders" and n >= 2 and body[0].text == "@":
        recv, i = ("&self" if body[1].text == "ref" else "&mut self"), 2
        while i < n:
            i, m = collect_meta(body, i)
            if i >= n: break
            pub, j = is_plain_pub(body, i)
            if j + 2 >= n or body[j].text != "fn" or body[j + 1].kind != "IDENT" or body[j + 2].text != "(":
                i = skip_to(body, i, n, False); continue
            fn_name, line, p_end = body[j + 1].text, body[j + 1].line, find_matching(body, j + 2)
            params_str, j, ret_toks = clean_params(body[j + 3 : p_end], recv), p_end + 1, []
            if j < n and body[j].text == "->": ret_toks, j = collect_clause(body, j + 1, (";",))
            i = skip_to(body, j, n, False)
            if pub:
                ret_str = render_tokens(ret_toks)
                emit(fn_name, f"{params_str} -> {ret_str}" if ret_str and ret_str != "()" else params_str, m, line)
    return entries


def parse_impl_block(
    toks: list[Tok], brace_idx: int, owner: str, rel: str, warnings: list[str], env_cfgs: tuple[str, ...]
) -> tuple[list[Entry], int]:
    end, entries, i = find_matching(toks, brace_idx), [], brace_idx + 1
    while i < end:
        i, m = collect_meta(toks, i)
        if i >= end: break
        j, macro_ident = i, None
        while j < end and toks[j].kind == "IDENT":
            macro_ident, j = toks[j].text, j + 1
            if j < end and toks[j].text == "::": j += 1
            else: break
        if macro_ident and j + 1 < end and toks[j].text == "!" and toks[j + 1].text in ("{", "(", "["):
            m_end = find_matching(toks, j + 1)
            next_i = m_end + 2 if m_end + 1 < end and toks[m_end + 1].text == ";" else m_end + 1
            if not m.cfg_test and not m.hidden:
                if macro_ident in KNOWN_MACROS:
                    entries.extend(parse_macro(macro_ident, toks[j + 2 : m_end], owner, rel, combine_cfgs(env_cfgs, m.cfgs)))
                else: warnings.append(f"{rel}:{toks[i].line}: unhandled macro `{macro_ident}!` in `impl {owner}`")
            i = next_i; continue
        entry, next_i = parse_fn_item(toks, i, owner, rel, m, env_cfgs)
        if entry is not None: entries.append(entry)
        i = max(next_i, i + 1)
    return entries, end + 1


def collect_mod_cfgs(src_root: Path, repo_root: Path) -> dict[str, tuple[str, ...]]:
    mod_cfgs: dict[str, tuple[str, ...]] = {}
    for path in sorted(src_root.rglob("*.rs")):
        rel = path.relative_to(repo_root).as_posix()
        if TEST_FILE_RE.search(rel): continue
        src = path.read_text(encoding="utf-8")
        if "#[cfg(" not in src or "mod " not in src: continue
        toks = tokenize(src)
        i, n = 0, len(toks)
        base = rel.rsplit("/", 1)[0] if rel.endswith(("/mod.rs", "/lib.rs")) else rel[:-3]
        parent_dir = rel.rsplit("/", 1)[0]
        while i < n:
            i, m = collect_meta(toks, i)
            if i >= n: break
            if m.cfg_test: i = skip_to(toks, i, n, True); continue
            _, after_vis = is_plain_pub(toks, i)
            if m.cfgs and after_vis + 2 < n and toks[after_vis].text == "mod" and toks[after_vis + 1].kind == "IDENT" and toks[after_vis + 2].text == ";":
                cfgs = tuple(c for c in m.cfgs if c != FULL_RUNTIME_CFG)
                if cfgs:
                    mod_name = toks[after_vis + 1].text
                    for tgt in ((f"{parent_dir}/{m.path}",) if m.path else (f"{base}/{mod_name}.rs", f"{base}/{mod_name}/")):
                        mod_cfgs[tgt] = combine_cfgs(mod_cfgs.get(tgt, ()), cfgs)
                i = after_vis + 3; continue
            i = skip_to(toks, i, n, True)
    return mod_cfgs


def parse_file(path: Path, rel: str, warnings: list[str], file_cfgs: tuple[str, ...]) -> list[Entry]:
    src = path.read_text(encoding="utf-8")
    if not any(t in src for t in TARGET_TYPES): return []
    toks = tokenize(src)
    entries, i, n, mod_stack = [], 0, len(toks), []
    while i < n:
        while mod_stack and i >= mod_stack[-1][0]: mod_stack.pop()
        env_cfgs = combine_cfgs(file_cfgs, *(c for _, c in mod_stack))
        i, m = collect_meta(toks, i)
        if i >= n: break
        if m.cfg_test: i = skip_to(toks, i, n, True); continue
        pub, after_pub = is_plain_pub(toks, i)
        if pub and not m.hidden and after_pub + 1 < n and toks[after_pub].text == "struct" and toks[after_pub + 1].text == "AppSpec":
            j = after_pub + 2
            while j < n and toks[j].text not in ("{", ";"):
                j = find_matching(toks, j) + 1 if toks[j].text in ("(", "[", "<") else j + 1
            if j < n and toks[j].text == "{":
                f_entries, i = parse_struct_fields(toks, j, "AppSpec", rel, combine_cfgs(env_cfgs, m.cfgs))
                entries.extend(f_entries); continue
        if toks[i].kind == "IDENT" and toks[i].text == "impl":
            owner, brace_idx = parse_impl_target(toks, i)
            if owner is not None and not m.hidden and brace_idx < n and toks[brace_idx].text == "{":
                m_entries, i = parse_impl_block(toks, brace_idx, owner, rel, warnings, combine_cfgs(env_cfgs, m.cfgs))
                entries.extend(m_entries); continue
            i = skip_to(toks, i, n, True); continue
        _, after_mod = is_plain_pub(toks, i)
        if after_mod < n and toks[after_mod].text == "mod":
            j = after_mod + 2 if after_mod + 1 < n and toks[after_mod + 1].kind == "IDENT" else after_mod + 1
            if j < n and toks[j].text == "{":
                mod_stack.append((find_matching(toks, j), m.cfgs)); i = j + 1; continue
        i = i + 1 if toks[i].text == "}" else skip_to(toks, i, n, True)
    return entries


def collect_index_entries(repo_root: Path) -> tuple[dict[str, list[Entry]], list[str]]:
    src_roots = [repo_root / "crates" / "rune" / "src"]
    rune_el_src = repo_root / "crates" / "rune-el" / "src"
    if rune_el_src.is_dir():
        src_roots.append(rune_el_src)
    rune_runtime_src = repo_root / "crates" / "rune-runtime" / "src"
    if rune_runtime_src.is_dir():
        src_roots.append(rune_runtime_src)
    rune_runtime_a11y_src = repo_root / "crates" / "rune-runtime-a11y" / "src"
    if rune_runtime_a11y_src.is_dir():
        src_roots.append(rune_runtime_a11y_src)
    rune_runtime_paint_src = repo_root / "crates" / "rune-runtime-paint" / "src"
    if rune_runtime_paint_src.is_dir():
        src_roots.append(rune_runtime_paint_src)
    rune_host_src = repo_root / "crates" / "rune-host" / "src"
    if rune_host_src.is_dir():
        src_roots.append(rune_host_src)
    rune_shell_src = repo_root / "crates" / "rune-shell" / "src"
    if rune_shell_src.is_dir():
        src_roots.append(rune_shell_src)
    rune_devtools_src = repo_root / "crates" / "rune-devtools" / "src"
    if rune_devtools_src.is_dir():
        src_roots.append(rune_devtools_src)
    entries, warnings = [], []
    for src_root in src_roots:
        mod_cfgs = collect_mod_cfgs(src_root, repo_root)
        for path in sorted(src_root.rglob("*.rs")):
            rel = path.relative_to(repo_root).as_posix()
            if not TEST_FILE_RE.search(rel):
                f_cfgs = combine_cfgs(*(c for k, c in mod_cfgs.items() if rel == k or (k.endswith("/") and rel.startswith(k))))
                entries.extend(parse_file(path, rel, warnings, f_cfgs))
    buckets: dict[tuple[str, str, str, str], list[Entry]] = {}
    for e in sorted(entries, key=lambda x: (x.owner, x.kind, x.name, x.rel_path, x.line)):
        buckets.setdefault((e.owner, e.kind, e.name, e.signature), []).append(e)
    grouped: dict[str, list[Entry]] = {t: [] for t in TARGET_TYPES}
    for group in buckets.values():
        best = next((e for e in group if e.summary), group[0])
        grouped[best.owner].append(best._replace(cfg=merge_arm_cfgs([e.cfg for e in group])))
    for t in TARGET_TYPES:
        grouped[t].sort(key=lambda x: (0 if x.kind == "field" else 1, x.name, x.rel_path, x.line))
    return grouped, warnings


def generate_index(repo_root: Path) -> tuple[str, list[str]]:
    grouped, warnings = collect_index_entries(repo_root)
    total = sum(len(v) for v in grouped.values())
    counts = ", ".join(f"`{t}` ({len(grouped[t])})" for t in TARGET_TYPES)
    lines = [
        "# Rune Builder & Runtime API Index",
        "",
        "Generated by `python3 scripts/gen-api-index.py`. Do not edit by hand; re-run the script",
        "and verify with `python3 scripts/gen-api-index.py --check` when adding or changing public",
        "methods on `El`, `Cx`, `Tx`, `App`, or `AppSpec`.",
        "",
        f"Flat, greppable index of {total} public entries across {counts} (including macro-generated",
        "builder, setter, handler, and forwarder methods). Feature- or platform-gated entries are",
        "marked with `` `[cfg(...)]` ``. Search with e.g. `rg on_input_change docs/api-index.md`.",
        "",
    ]
    for t in TARGET_TYPES:
        lines.extend([f"## {t} ({len(grouped[t])})", "", *(item.format_line() for item in grouped[t]), ""])
    return "\n".join(lines), warnings


def generate_index_json(repo_root: Path) -> tuple[str, list[str]]:
    grouped, warnings = collect_index_entries(repo_root)
    types_out: dict[str, list[dict[str, object]]] = {}
    for t in TARGET_TYPES:
        rows: list[dict[str, object]] = []
        for item in grouped[t]:
            row: dict[str, object] = {
                "owner": item.owner,
                "name": item.name,
                "kind": item.kind,
                "signature": item.signature,
                "summary": item.summary,
                "path": item.rel_path,
                "line": item.line,
                "cfg": item.cfg or None,
            }
            if item.owner == "El" and item.kind != "field":
                sem = EL_A11Y_SEMANTICS.get(item.name)
                if sem is not None:
                    row["a11y"] = dict(sem)
            rows.append(row)
        types_out[t] = rows
    payload = {
        "schema": A11Y_JSON_SCHEMA,
        "types": types_out,
        "kit_components": KIT_A11Y_COMPONENTS,
    }
    return json.dumps(payload, indent=2, sort_keys=False) + "\n", warnings


def _resolve_mod_dir(rel: str, cur_dir: str | None, mod_name: str, path_attr: str | None) -> str:
    if path_attr:
        base = cur_dir if cur_dir is not None else rel.rsplit("/", 1)[0]
        return posixpath.normpath(f"{base}/{path_attr.replace(chr(92), '/')}")
    if cur_dir is not None:
        return f"{cur_dir}/{mod_name}"
    base = rel.rsplit("/", 1)[0] if rel.endswith(("/mod.rs", "/lib.rs")) else rel[:-3]
    return f"{base}/{mod_name}"


def _mod_targets(rel: str, cur_dir: str | None, mod_name: str, path_attr: str | None) -> tuple[str, ...]:
    if path_attr:
        joined = _resolve_mod_dir(rel, cur_dir, mod_name, path_attr)
        if joined.endswith("/mod.rs"):
            return (joined, f"{joined[:-7]}/")
        return (joined,)
    mod_dir = _resolve_mod_dir(rel, cur_dir, mod_name, None)
    return (f"{mod_dir}.rs", f"{mod_dir}/")


def _matches_any(rel: str, targets: set[str] | list[str]) -> bool:
    return any(rel == k or (k.endswith("/") and rel.startswith(k)) for k in targets)


def _merge_kit_cfgs(arm_cfgs: list[str]) -> str:
    if any(c == "" for c in arm_cfgs): return ""
    uniq = list(dict.fromkeys(arm_cfgs))
    if len(uniq) == 1: return uniq[0]
    parts = [split_cfg_args(c[4:-1]) if (c.startswith("all(") and c.endswith(")")) else [c] for c in uniq]
    common = [x for x in parts[0] if all(x in p for p in parts[1:])]
    if common:
        rest = [format_cfg(tuple(x for x in p if x not in common)) for p in parts]
        merged_rest = merge_arm_cfgs(rest)
        return format_cfg(tuple(common) + ((merged_rest,) if merged_rest else ()))
    return merge_arm_cfgs(uniq)


def collect_kit_mod_info(
    file_toks: list[tuple[str, list[Tok]]],
) -> tuple[dict[str, tuple[str, ...]], set[str]]:
    excluded_targets: set[str] = set()
    edges: list[tuple[str, tuple[str, ...], tuple[str, ...], tuple[str, ...], bool]] = []
    for rel, toks in file_toks:
        i, n = 0, len(toks)
        mod_stack: list[tuple[int, str, tuple[str, ...], bool]] = []
        while i < n:
            while mod_stack and i >= mod_stack[-1][0]: mod_stack.pop()
            i, m = collect_meta(toks, i)
            if i >= n: break
            _, after_vis = is_plain_pub(toks, i)
            if after_vis + 2 < n and toks[after_vis].text == "mod" and toks[after_vis + 1].kind == "IDENT":
                mod_name, nxt = toks[after_vis + 1].text, toks[after_vis + 2].text
                cur_dir = mod_stack[-1][1] if mod_stack else None
                in_excluded = mod_stack[-1][3] if mod_stack else False
                is_excl = in_excluded or m.cfg_test or m.hidden
                if nxt == ";":
                    targets = _mod_targets(rel, cur_dir, mod_name, m.path)
                    direct = (targets[0],) if m.path else (targets[0], f"{targets[1]}mod.rs")
                    cfgs = () if is_excl else combine_cfgs(*(c for _, _, c, _ in mod_stack), m.cfgs)
                    edges.append((rel, targets, direct, cfgs, is_excl))
                    if is_excl:
                        excluded_targets.update(targets)
                    i = after_vis + 3; continue
                if nxt == "{":
                    end = find_matching(toks, after_vis + 2)
                    mod_dir = _resolve_mod_dir(rel, cur_dir, mod_name, m.path)
                    if is_excl and not m.path:
                        excluded_targets.add(f"{mod_dir}/")
                    mod_stack.append((end, mod_dir, () if is_excl else m.cfgs, is_excl))
                    i = after_vis + 3; continue
            i = i + 1 if toks[i].text == "}" else skip_to(toks, i, n, True)

    if excluded_targets:
        changed = True
        while changed:
            changed = False
            for src_rel, targets, _, _, is_excl in edges:
                if not is_excl and _matches_any(src_rel, excluded_targets):
                    before = len(excluded_targets)
                    excluded_targets.update(targets)
                    if len(excluded_targets) > before:
                        changed = True
        all_files = {rel for rel, _ in file_toks}
        live_files = {rel for rel in all_files if not _matches_any(rel, excluded_targets)}
        changed = True
        while changed:
            changed = False
            for src_rel, _, direct, _, is_excl in edges:
                if not is_excl and src_rel in live_files:
                    for tgt in direct:
                        if tgt in all_files and tgt not in live_files:
                            live_files.add(tgt)
                            changed = True
        excluded = all_files - live_files
    else:
        excluded = set()

    mod_cfgs: dict[str, tuple[str, ...]] = {}
    while True:
        sorted_cfgs = sorted(mod_cfgs.items())
        next_cfgs: dict[str, tuple[str, ...]] = {}
        for src_rel, targets, _, edge_cfgs, is_excl in edges:
            if is_excl or src_rel in excluded:
                continue
            src_cfgs = combine_cfgs(
                *(c for k, c in sorted_cfgs if src_rel == k or (k.endswith("/") and src_rel.startswith(k))),
                edge_cfgs,
            )
            if not src_cfgs:
                continue
            for tgt in targets:
                next_cfgs[tgt] = combine_cfgs(next_cfgs.get(tgt, ()), src_cfgs)
        if next_cfgs.keys() == mod_cfgs.keys() and all(
            len(next_cfgs[k]) == len(mod_cfgs[k]) for k in next_cfgs
        ):
            break
        mod_cfgs = next_cfgs
    return mod_cfgs, excluded


def skip_fn_qualifiers(toks: list[Tok], i: int, end: int) -> tuple[list[str], int]:
    quals: list[str] = []
    if i < end and toks[i].kind == "IDENT" and toks[i].text == "const":
        if i + 1 < end and toks[i + 1].kind == "IDENT" and toks[i + 1].text in ("fn", "unsafe", "extern"):
            quals.append("const"); i += 1
    while i < end and toks[i].kind == "IDENT" and toks[i].text in ("async", "unsafe", "extern"):
        if toks[i].text == "extern" and i + 1 < end and toks[i + 1].kind == "STR":
            quals.append(f"extern {toks[i + 1].text}"); i += 2
        else:
            quals.append(toks[i].text); i += 1
    return quals, i


def _strip_param_attrs(toks: list[Tok]) -> list[Tok]:
    out, i, n = [], 0, len(toks)
    while i < n:
        if toks[i].text == "#" and i + 1 < n and toks[i + 1].text == "[":
            i = find_matching(toks, i + 1) + 1
        elif toks[i].kind == "DOC":
            i += 1
        else:
            out.append(toks[i]); i += 1
    return out


def format_kit_fn(
    toks: list[Tok], fn_idx: int, end: int, quals: list[str], prefix: str
) -> tuple[str | None, str, int]:
    if fn_idx + 1 >= end or toks[fn_idx].text != "fn" or toks[fn_idx + 1].kind != "IDENT":
        return None, "", skip_to(toks, fn_idx, end, True)
    name, j, gen_str = toks[fn_idx + 1].text, fn_idx + 2, ""
    if j < end and toks[j].text == "<":
        g_end = find_matching(toks, j); gen_str, j = render_tokens(toks[j : g_end + 1]), g_end + 1
    if j >= end or toks[j].text != "(":
        return None, "", skip_to(toks, fn_idx, end, True)
    p_end = find_matching(toks, j)
    cleaned_params: list[str] = []
    for part in split_top_commas(_strip_param_attrs(toks[j + 1 : p_end])):
        if len(part) >= 3 and part[0].kind == "IDENT" and part[0].text == "mut" and part[1].kind == "IDENT" and part[2].text == ":":
            part = part[1:]
        elif len(part) >= 2 and part[0].kind == "IDENT" and part[0].text == "mut" and part[1].text == "self":
            part = part[1:]
        cleaned_params.append(render_tokens(part))
    params_str = f"({', '.join(cleaned_params)})"
    j, ret_toks, where_toks = p_end + 1, [], []
    if j < end and toks[j].text == "->":
        ret_toks, j = collect_clause(toks, j + 1, ("{", ";", "where"))
    if j < end and toks[j].kind == "IDENT" and toks[j].text == "where":
        where_toks, j = collect_clause(toks, j, ("{", ";"))
    next_i = skip_to(toks, j, end, True)
    ret_str = render_tokens(ret_toks)
    sig = f"{gen_str}{params_str}" + (f" -> {ret_str}" if ret_str and ret_str != "()" else "")
    if where_toks:
        sig += " " + re.sub(r",\s*$", "", render_tokens(where_toks))
    q = f"{' '.join(quals)} " if quals else ""
    return name, f"{q}fn {prefix}{name}{sig}", next_i


def _expand_use_tree(
    toks: list[Tok], prefix: str, env_cfgs: tuple[str, ...]
) -> list[tuple[str, tuple[str, ...]]]:
    i, m = collect_meta(toks, 0)
    if m.cfg_test or m.hidden or i >= len(toks): return []
    cfgs = combine_cfgs(env_cfgs, m.cfgs)
    rest = [t for t in toks[i:] if t.kind != "DOC"]
    if not rest: return []
    for idx, t in enumerate(rest):
        if t.text == "{":
            end = find_matching(rest, idx)
            head = "".join(x.text for x in rest[:idx]).rstrip(":")
            sub_prefix = f"{prefix}::{head}" if (prefix and head) else (prefix or head)
            out: list[tuple[str, tuple[str, ...]]] = []
            for part in split_top_commas(rest[idx + 1 : end]):
                out.extend(_expand_use_tree(part, sub_prefix, cfgs))
            return out
    as_idx = next((idx for idx, t in enumerate(rest) if t.kind == "IDENT" and t.text == "as"), -1)
    path_part = "".join(t.text for t in (rest[:as_idx] if as_idx != -1 else rest))
    alias_part = "".join(t.text for t in rest[as_idx + 1 :]) if as_idx != -1 else ""
    if path_part == "self":
        full = prefix
    elif prefix:
        full = f"{prefix}::{path_part}"
    else:
        full = path_part
    if not full: return []
    return [(f"{full} as {alias_part}" if alias_part else full, cfgs)]


def _parse_kit_tuple_fields(toks: list[Tok], open_idx: int) -> tuple[str, int]:
    end = find_matching(toks, open_idx)
    rendered: list[str] = []
    for part in split_top_commas(toks[open_idx + 1 : end]):
        fi, fm = collect_meta(part, 0)
        if fm.cfg_test or fi >= len(part): continue
        fpub, fj = is_plain_pub(part, fi)
        if fpub and not fm.hidden:
            ty = render_tokens(part[fj:])
            cfg_tag = f"#[cfg({format_cfg(fm.cfgs)})] " if fm.cfgs else ""
            rendered.append(f"{cfg_tag}pub {ty}")
        else:
            rendered.append("_")
    return f"({', '.join(rendered)})", end + 1


def _parse_kit_enum_variants(
    toks: list[Tok], brace_idx: int, owner: str, rel: str, env_cfgs: tuple[str, ...]
) -> tuple[list[KitEntry], int]:
    end, entries, i = find_matching(toks, brace_idx), [], brace_idx + 1
    while i < end:
        i, vm = collect_meta(toks, i)
        if i >= end: break
        if toks[i].kind != "IDENT":
            i = skip_to(toks, i, end, False); continue
        vname, j = toks[i].text, i + 1
        body_str = ""
        if j < end and toks[j].text == "(":
            p_end = find_matching(toks, j)
            t_fields = []
            for part in split_top_commas(toks[j + 1 : p_end]):
                fi, fm = collect_meta(part, 0)
                if not fm.cfg_test and not fm.hidden and fi < len(part):
                    ftag = f"#[cfg({format_cfg(fm.cfgs)})] " if fm.cfgs else ""
                    t_fields.append(f"{ftag}{render_tokens(part[fi:])}")
            body_str, j = f"({', '.join(t_fields)})", p_end + 1
        elif j < end and toks[j].text == "{":
            s_end = find_matching(toks, j)
            s_fields = []
            for part in split_top_commas(toks[j + 1 : s_end]):
                fi, fm = collect_meta(part, 0)
                if not fm.cfg_test and not fm.hidden and fi + 1 < len(part) and part[fi].kind == "IDENT" and part[fi + 1].text == ":":
                    ftag = f"#[cfg({format_cfg(fm.cfgs)})] " if fm.cfgs else ""
                    s_fields.append(f"{ftag}{part[fi].text}: {render_tokens(part[fi + 2 :])}")
            body_str, j = f" {{ {', '.join(s_fields)} }}", s_end + 1
        while j < end and toks[j].text != ",":
            if toks[j].kind == "PUNCT" and toks[j].text in ("(", "[", "{"):
                j = find_matching(toks, j) + 1
            else:
                j += 1
        i = j + 1 if j < end and toks[j].text == "," else j
        if not vm.hidden and not vm.cfg_test:
            ne = "#[non_exhaustive] " if vm.non_exhaustive else ""
            entries.append(KitEntry(owner, 2, vname, f"{ne}{owner}::{vname}{body_str}", rel, format_cfg(combine_cfgs(env_cfgs, vm.cfgs))))
    return entries, end + 1


def _parse_kit_trait_items(
    toks: list[Tok], brace_idx: int, owner: str, rel: str, env_cfgs: tuple[str, ...]
) -> tuple[list[KitEntry], int]:
    end, entries, i = find_matching(toks, brace_idx), [], brace_idx + 1
    while i < end:
        i, tm = collect_meta(toks, i)
        if i >= end: break
        if tm.cfg_test or tm.hidden:
            i = skip_to(toks, i, end, True); continue
        cfgs = format_cfg(combine_cfgs(env_cfgs, tm.cfgs))
        _, j = is_plain_pub(toks, i)
        quals, k = skip_fn_qualifiers(toks, j, end)
        if k < end and toks[k].text == "fn":
            name, text, next_i = format_kit_fn(toks, k, end, quals, f"{owner}::")
            if name is not None:
                entries.append(KitEntry(owner, 4, name, text, rel, cfgs))
            i = max(next_i, i + 1); continue
        if k + 1 < end and toks[k].text == "type" and toks[k + 1].kind == "IDENT":
            tname = toks[k + 1].text
            clause, end_c = collect_clause(toks, k + 2, (";",))
            rendered = render_tokens(clause)
            sep = "" if (not rendered or rendered[0] in ("<", ":")) else " "
            entries.append(KitEntry(owner, 3, tname, f"type {owner}::{tname}{sep}{rendered}", rel, cfgs))
            i = min(end_c + 1, end); continue
        if k + 1 < end and toks[k].text == "const" and toks[k + 1].kind == "IDENT":
            cname = toks[k + 1].text
            clause, _ = collect_clause(toks, k + 2, ("=", ";"))
            rendered = render_tokens(clause)
            entries.append(KitEntry(owner, 3, cname, f"const {owner}::{cname}{rendered}", rel, cfgs))
            i = skip_to(toks, k + 2, end, True); continue
        i = skip_to(toks, i, end, True)
    return entries, end + 1


def _parse_kit_impl_block(
    toks: list[Tok], brace_idx: int, owner: str, rel: str, env_cfgs: tuple[str, ...]
) -> tuple[list[KitEntry], int]:
    end, entries, i = find_matching(toks, brace_idx), [], brace_idx + 1
    while i < end:
        i, im = collect_meta(toks, i)
        if i >= end: break
        if im.cfg_test or im.hidden:
            i = skip_to(toks, i, end, True); continue
        pub, j = is_plain_pub(toks, i)
        quals, k = skip_fn_qualifiers(toks, j, end)
        if k < end and toks[k].text == "fn":
            name, text, next_i = format_kit_fn(toks, k, end, quals, f"{owner}::")
            if pub and name is not None:
                entries.append(KitEntry(owner, 4, name, f"pub {text}", rel, format_cfg(combine_cfgs(env_cfgs, im.cfgs))))
            i = max(next_i, i + 1); continue
        if pub and k + 1 < end and toks[k].text == "const" and toks[k + 1].kind == "IDENT":
            cname = toks[k + 1].text
            clause, _ = collect_clause(toks, k + 2, ("=", ";"))
            entries.append(KitEntry(owner, 3, cname, f"pub const {owner}::{cname}{render_tokens(clause)}", rel, format_cfg(combine_cfgs(env_cfgs, im.cfgs))))
            i = skip_to(toks, k + 2, end, True); continue
        if pub and k + 1 < end and toks[k].text == "type" and toks[k + 1].kind == "IDENT":
            tname = toks[k + 1].text
            clause, end_c = collect_clause(toks, k + 2, (";",))
            rendered = render_tokens(clause)
            sep = "" if (not rendered or rendered[0] in ("<", ":")) else " "
            entries.append(KitEntry(owner, 3, tname, f"pub type {owner}::{tname}{sep}{rendered}", rel, format_cfg(combine_cfgs(env_cfgs, im.cfgs))))
            i = min(end_c + 1, end); continue
        i = skip_to(toks, i, end, True)
    return entries, end + 1


def _parse_type_head(toks: list[Tok], name_idx: int, n: int, stops: tuple[str, ...]) -> tuple[str, str, int]:
    name, j, gen_str, where_str = toks[name_idx].text, name_idx + 1, "", ""
    if j < n and toks[j].text == "<":
        g_end = find_matching(toks, j); gen_str, j = render_tokens(toks[j : g_end + 1]), g_end + 1
    if j < n and toks[j].kind == "IDENT" and toks[j].text == "where":
        w_toks, j = collect_clause(toks, j, stops)
        where_str = " " + re.sub(r",\s*$", "", render_tokens(w_toks))
    return name, f"{name}{gen_str}{where_str}", j


def parse_kit_file(
    toks: list[Tok], rel: str, file_cfgs: tuple[str, ...], is_lib: bool, skip_impl_owners: frozenset[str]
) -> list[KitEntry]:
    entries, i, n, mod_stack = [], 0, len(toks), []
    while i < n:
        while mod_stack and i >= mod_stack[-1][0]: mod_stack.pop()
        env_cfgs = combine_cfgs(file_cfgs, *(c for _, c in mod_stack))
        i, m = collect_meta(toks, i)
        if i >= n: break
        if m.cfg_test or m.hidden:
            i = skip_to(toks, i, n, True); continue
        item_cfgs = combine_cfgs(env_cfgs, m.cfgs)
        cfg_str = format_cfg(item_cfgs)
        pub, j = is_plain_pub(toks, i)
        if j < n and toks[j].text == "macro_rules" and j + 2 < n and toks[j + 1].text == "!" and toks[j + 2].kind == "IDENT":
            if m.macro_export:
                mname = toks[j + 2].text
                entries.append(KitEntry(mname, 0, mname, f"#[macro_export] macro_rules! {mname}", rel, cfg_str))
            i = skip_to(toks, j + 3, n, True); continue
        quals, k = skip_fn_qualifiers(toks, j, n)
        if k >= n: break
        kw = toks[k].text
        if kw == "mod" and k + 1 < n and toks[k + 1].kind == "IDENT":
            mname, nxt_i = toks[k + 1].text, k + 2
            if pub:
                entries.append(KitEntry(mname, 0, mname, f"pub mod {mname}", rel, cfg_str))
            if nxt_i < n and toks[nxt_i].text == "{":
                mod_stack.append((find_matching(toks, nxt_i), m.cfgs))
                i = nxt_i + 1; continue
            i = skip_to(toks, nxt_i, n, True); continue
        if kw == "use":
            use_toks, end_u = collect_clause(toks, k + 1, (";",))
            if pub and is_lib:
                for path_str, u_cfgs in _expand_use_tree(use_toks, "", item_cfgs):
                    entries.append(KitEntry(path_str, 5, path_str, f"pub use {path_str}", rel, format_cfg(u_cfgs)))
            i = min(end_u + 1, n); continue
        if kw == "fn":
            name, text, next_i = format_kit_fn(toks, k, n, quals, "")
            if pub and name is not None:
                entries.append(KitEntry(name, 0, name, f"pub {text}", rel, cfg_str))
            i = max(next_i, i + 1); continue
        if kw in ("struct", "union") and k + 1 < n and toks[k + 1].kind == "IDENT":
            name, head, after = _parse_type_head(toks, k + 1, n, ("{", "(", ";"))
            ne = "#[non_exhaustive] " if m.non_exhaustive else ""
            if after < n and toks[after].text == "{":
                if pub:
                    entries.append(KitEntry(name, 0, name, f"{ne}pub {kw} {head}", rel, cfg_str))
                    f_entries, i = parse_struct_fields(toks, after, name, rel, item_cfgs)
                    for fe in f_entries:
                        entries.append(KitEntry(name, 1, fe.name, f"pub {name}.{fe.name}{fe.signature}", rel, fe.cfg))
                else:
                    i = find_matching(toks, after) + 1
                continue
            if after < n and toks[after].text == "(":
                tup, after_t = _parse_kit_tuple_fields(toks, after)
                w_str = ""
                if after_t < n and toks[after_t].kind == "IDENT" and toks[after_t].text == "where":
                    w_toks, after_t = collect_clause(toks, after_t, (";",))
                    w_str = " " + re.sub(r",\s*$", "", render_tokens(w_toks))
                if pub:
                    entries.append(KitEntry(name, 0, name, f"{ne}pub {kw} {head}{tup}{w_str}", rel, cfg_str))
                i = skip_to(toks, after_t, n, True); continue
            if pub:
                entries.append(KitEntry(name, 0, name, f"{ne}pub {kw} {head}", rel, cfg_str))
            i = skip_to(toks, after, n, True); continue
        if kw == "enum" and k + 1 < n and toks[k + 1].kind == "IDENT":
            name, head, after = _parse_type_head(toks, k + 1, n, ("{", ";"))
            if after < n and toks[after].text == "{":
                if pub:
                    ne = "#[non_exhaustive] " if m.non_exhaustive else ""
                    entries.append(KitEntry(name, 0, name, f"{ne}pub enum {head}", rel, cfg_str))
                    v_entries, i = _parse_kit_enum_variants(toks, after, name, rel, item_cfgs)
                    entries.extend(v_entries)
                else:
                    i = find_matching(toks, after) + 1
                continue
            i = skip_to(toks, after, n, True); continue
        if kw == "trait" and k + 1 < n and toks[k + 1].kind == "IDENT":
            tname = toks[k + 1].text
            head_toks, after = collect_clause(toks, k + 2, ("{", ";"))
            if after < n and toks[after].text == "{":
                if pub:
                    h_str = re.sub(r",\s*$", "", render_tokens(head_toks))
                    sep = "" if (not h_str or h_str[0] in ("<", ":")) else " "
                    q = f"{' '.join(quals)} " if quals else ""
                    entries.append(KitEntry(tname, 0, tname, f"pub {q}trait {tname}{sep}{h_str}", rel, cfg_str))
                    t_entries, i = _parse_kit_trait_items(toks, after, tname, rel, item_cfgs)
                    entries.extend(t_entries)
                else:
                    i = find_matching(toks, after) + 1
                continue
            i = skip_to(toks, after, n, True); continue
        if kw == "type" and k + 1 < n and toks[k + 1].kind == "IDENT":
            tname = toks[k + 1].text
            clause, end_c = collect_clause(toks, k + 2, (";",))
            if pub:
                rendered = render_tokens(clause)
                sep = "" if (not rendered or rendered[0] in ("<", ":")) else " "
                entries.append(KitEntry(tname, 0, tname, f"pub type {tname}{sep}{rendered}", rel, cfg_str))
            i = min(end_c + 1, n); continue
        if kw == "const" and k + 1 < n and toks[k + 1].kind == "IDENT":
            cname = toks[k + 1].text
            if pub and cname != "_":
                clause, _ = collect_clause(toks, k + 2, ("=", ";"))
                entries.append(KitEntry(cname, 0, cname, f"pub const {cname}{render_tokens(clause)}", rel, cfg_str))
            i = skip_to(toks, k + 2, n, True); continue
        if kw == "static" and k + 1 < n:
            is_mut = toks[k + 1].text == "mut" and k + 2 < n and toks[k + 2].kind == "IDENT"
            s_idx = k + 2 if is_mut else k + 1
            if pub and s_idx < n and toks[s_idx].kind == "IDENT":
                sname = toks[s_idx].text
                clause, _ = collect_clause(toks, s_idx + 1, ("=", ";"))
                mut_kw = "mut " if is_mut else ""
                entries.append(KitEntry(sname, 0, sname, f"pub static {mut_kw}{sname}{render_tokens(clause)}", rel, cfg_str))
            i = skip_to(toks, s_idx + 1, n, True); continue
        if kw == "impl":
            owner, brace_idx = parse_impl_target(toks, k, targets=None)
            if owner is not None and owner not in skip_impl_owners and brace_idx < n and toks[brace_idx].text == "{":
                m_entries, i = _parse_kit_impl_block(toks, brace_idx, owner, rel, item_cfgs)
                entries.extend(m_entries); continue
            i = skip_to(toks, k, n, True); continue
        i = i + 1 if toks[i].text == "}" else skip_to(toks, i, n, True)
    return entries


def _collect_kit_type_visibility(toks: list[Tok]) -> tuple[set[str], set[str]]:
    pub_types, non_pub_types, i, n, mod_stack = set(), set(), 0, len(toks), []
    while i < n:
        while mod_stack and i >= mod_stack[-1]: mod_stack.pop()
        i, m = collect_meta(toks, i)
        if i >= n: break
        if m.cfg_test:
            i = skip_to(toks, i, n, True); continue
        pub, j = is_plain_pub(toks, i)
        if j + 1 < n and toks[j].text == "mod" and toks[j + 1].kind == "IDENT" and j + 2 < n and toks[j + 2].text == "{":
            if m.hidden:
                i = find_matching(toks, j + 2) + 1; continue
            mod_stack.append(find_matching(toks, j + 2)); i = j + 3; continue
        if j + 1 < n and toks[j].text in ("struct", "enum", "union") and toks[j + 1].kind == "IDENT":
            (pub_types if (pub and not m.hidden) else non_pub_types).add(toks[j + 1].text)
        i = i + 1 if toks[i].text == "}" else skip_to(toks, i, n, True)
    return pub_types, non_pub_types


def collect_kit_entries(repo_root: Path) -> list[tuple[str, list[KitEntry], list[KitEntry]]]:
    result: list[tuple[str, list[KitEntry], list[KitEntry]]] = []
    for crate in KIT_CRATES:
        src_root = repo_root / "crates" / crate / "src"
        if not src_root.is_dir():
            continue
        file_toks: list[tuple[str, list[Tok]]] = []
        for path in sorted(src_root.rglob("*.rs")):
            rel = path.relative_to(repo_root).as_posix()
            if not TEST_FILE_RE.search(rel):
                file_toks.append((rel, tokenize(path.read_text(encoding="utf-8"))))
        mod_cfgs, excluded = collect_kit_mod_info(file_toks)
        sorted_mod_cfgs = sorted(mod_cfgs.items())
        lib_rel = f"crates/{crate}/src/lib.rs"
        parsed_files: list[tuple[str, list[Tok], tuple[str, ...]]] = []
        pub_types: set[str] = set()
        non_pub_types: set[str] = set()
        for rel, toks in file_toks:
            if _matches_any(rel, excluded):
                continue
            f_cfgs = combine_cfgs(*(c for k, c in sorted_mod_cfgs if rel == k or (k.endswith("/") and rel.startswith(k))))
            pt, npt = _collect_kit_type_visibility(toks)
            pub_types.update(pt); non_pub_types.update(npt)
            parsed_files.append((rel, toks, f_cfgs))
        skip_owners = frozenset(non_pub_types - pub_types)
        raw_entries: list[KitEntry] = []
        for rel, toks, f_cfgs in parsed_files:
            raw_entries.extend(parse_kit_file(toks, rel, f_cfgs, rel == lib_rel, skip_owners))
        buckets: dict[tuple[str, int, str, str, str], list[str]] = {}
        for e in sorted(raw_entries, key=lambda x: (x.group, x.rank, x.name, x.text, x.rel_path, x.cfg)):
            buckets.setdefault((e.group, e.rank, e.name, e.text, e.rel_path), []).append(e.cfg)
        items: list[KitEntry] = []
        reexports: list[KitEntry] = []
        for (group, rank, name, text, rel_path), cfgs in buckets.items():
            merged = KitEntry(group, rank, name, text, rel_path, _merge_kit_cfgs(cfgs))
            (reexports if rank == 5 else items).append(merged)
        items.sort(key=lambda x: (x.group, x.rank, x.name, x.text, x.rel_path, x.cfg))
        reexports.sort(key=lambda x: (x.text, x.rel_path, x.cfg))
        result.append((crate, items, reexports))
    return result


def generate_kit_index(repo_root: Path) -> tuple[str, list[str]]:
    lines = [
        "# Rune Headless & Kit Core Public API Index",
        "",
        "Generated by `python3 scripts/gen-api-index.py --kit`. Do not edit by hand; re-run the script",
        "and verify with `python3 scripts/gen-api-index.py --kit --check` when adding, removing, or",
        "changing public items in `crates/rune-headless/src` or `crates/rune-kit-core/src`.",
        "",
        "Zero-cargo surface snapshot of explicit `pub` declarations (types, public fields, enum variants,",
        "traits and associated items, free functions, constants, statics, type aliases, modules, exported",
        "macros, and inherent `pub` items on non-private types) plus crate-root `pub use` re-exports from",
        "`src/lib.rs`, without expanding crate-local declarative macros or running nightly rustdoc.",
        "Feature- or platform-gated entries are marked with `` `[cfg(...)]` ``. Source line numbers,",
        "doc-comment prose, `const`/`static` initializers, and section counts are omitted so body-only",
        "edits and unrelated parallel PRs stay churn- and conflict-free.",
        "",
    ]
    for crate, items, reexports in collect_kit_entries(repo_root):
        lines.append(f"## {crate}")
        lines.append("")
        lines.extend(item.format_line() for item in items)
        lines.append("")
        if reexports:
            lines.append(f"### {crate} root re-exports")
            lines.append("")
            lines.extend(item.format_line() for item in reexports)
            lines.append("")
    return "\n".join(lines), []


def generate_kit_index_json(repo_root: Path) -> tuple[str, list[str]]:
    crates_out: dict[str, dict[str, list[dict[str, object]]]] = {}
    for crate, items, reexports in collect_kit_entries(repo_root):
        crates_out[crate] = {
            "items": [
                {
                    "group": e.group,
                    "name": e.name,
                    "text": e.text,
                    "path": e.rel_path,
                    "cfg": e.cfg or None,
                }
                for e in items
            ],
            "reexports": [
                {
                    "text": e.text,
                    "path": e.rel_path,
                    "cfg": e.cfg or None,
                }
                for e in reexports
            ],
        }
    payload = {
        "schema": A11Y_JSON_SCHEMA,
        "crates": crates_out,
        "components_a11y": KIT_A11Y_COMPONENTS,
    }
    return json.dumps(payload, indent=2, sort_keys=False) + "\n", []


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Generate or check docs/api-index.md (or docs/kit-api-index.md with --kit).")
    parser.add_argument("--kit", action="store_true", help="Generate or check docs/kit-api-index.md for rune-headless and rune-kit-core.")
    parser.add_argument("--json", action="store_true", help="Emit a machine-readable JSON index (with accessibility semantics) to stdout or --out.")
    parser.add_argument("--check", action="store_true", help="Exit non-zero if the generated index is out of date.")
    parser.add_argument("--repo", type=Path, default=Path(__file__).resolve().parent.parent)
    parser.add_argument("--out", type=Path, default=None)
    args = parser.parse_args(argv)
    repo_root = args.repo.resolve()
    if args.json:
        if args.kit:
            content, warnings = generate_kit_index_json(repo_root)
            out_path = args.out or (repo_root / "docs" / "kit-api-index.json")
            regen_cmd = "python3 scripts/gen-api-index.py --kit --json --out docs/kit-api-index.json"
        else:
            content, warnings = generate_index_json(repo_root)
            out_path = args.out or (repo_root / "docs" / "api-index.json")
            regen_cmd = "python3 scripts/gen-api-index.py --json --out docs/api-index.json"
        for w in warnings: print(f"warning: {w}", file=sys.stderr)
        if not args.check and args.out is None:
            sys.stdout.write(content)
            return 0
    elif args.kit:
        out_path = args.out or (repo_root / "docs" / "kit-api-index.md")
        content, warnings = generate_kit_index(repo_root)
        regen_cmd = "python3 scripts/gen-api-index.py --kit"
        for w in warnings: print(f"warning: {w}", file=sys.stderr)
    else:
        out_path = args.out or (repo_root / "docs" / "api-index.md")
        content, warnings = generate_index(repo_root)
        regen_cmd = "python3 scripts/gen-api-index.py"
        for w in warnings: print(f"warning: {w}", file=sys.stderr)
    if args.check:
        try: display = out_path.relative_to(repo_root).as_posix()
        except ValueError: display = str(out_path)
        if not out_path.exists() or out_path.read_text(encoding="utf-8").replace("\r\n", "\n") != content:
            print(f"{display} is missing or out of date; run `{regen_cmd}`.", file=sys.stderr)
            return 1
        return 0
    out_path.parent.mkdir(parents=True, exist_ok=True)
    out_path.write_text(content, encoding="utf-8", newline="\n")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())