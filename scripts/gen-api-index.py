#!/usr/bin/env python3
"""Generate and verify docs/api-index.md from crates/rune/src without cargo.

Parses explicit `pub fn` items and declarative builder/setter/handler/forwarder
macros on `El`, `Cx`, `Tx`, `App`, and `AppSpec` (plus `pub` fields on `AppSpec`).
"""

from __future__ import annotations

import argparse
import re
import sys
from pathlib import Path
from typing import NamedTuple

TARGET_TYPES = ("El", "Cx", "Tx", "App", "AppSpec")
TARGET_SET = frozenset(TARGET_TYPES)
KNOWN_MACROS = frozenset({
    "app_setters", "canvas_handlers", "cx_core_forwarders",
    "el_cold_setters", "el_handler_setters", "el_setter_pairs",
    "live_binding_setters",
})
TEST_FILE_RE = re.compile(r"(^|/)(tests?\.rs|.*_tests?\.rs|tests/)")
RAW_STR_RE = re.compile(r'(?:[bc])?r(#*)"')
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


class Entry(NamedTuple):
    owner: str; name: str; kind: str; signature: str; summary: str; rel_path: str; line: int

    def format_line(self) -> str:
        head = f"{self.owner}.{self.name}{self.signature}" if self.kind == "field" else f"{self.owner}::{self.name}{self.signature}"
        return f"- `{head}` — {self.summary} [{self.rel_path}:{self.line}]" if self.summary else f"- `{head}` [{self.rel_path}:{self.line}]"


def tokenize(src: str) -> list[Tok]:
    toks: list[Tok] = []
    n, pos, line = len(src), 0, 1
    while pos < n:
        m = TOKEN_RE.match(src, pos)
        assert m is not None
        kind, text, pos = m.lastgroup, m.group(), m.end()
        if kind == "NL":
            line += 1
        elif kind == "WS":
            continue
        elif kind == "LCOMMENT":
            if text.startswith("///") and not text.startswith("////"):
                toks.append(Tok("DOC", text[3:].strip(), line))
        elif kind == "BCOMMENT":
            start_line = line
            is_doc = pos < n and src[pos] == "*" and not (pos + 1 < n and src[pos + 1] in ("*", "/"))
            depth, j = 1, pos
            while j < n and depth > 0:
                if src[j] == "\n":
                    line += 1
                elif src[j : j + 2] == "/*":
                    depth += 1
                    j += 1
                elif src[j : j + 2] == "*/":
                    depth -= 1
                    j += 1
                j += 1
            if is_doc:
                cleaned = " ".join(l.strip().lstrip("*").strip() for l in src[pos + 1 : j - 2].splitlines()).strip()
                if cleaned:
                    toks.append(Tok("DOC", cleaned, start_line))
            pos = j
        elif kind == "RAWSTR":
            start_line = line
            rm = RAW_STR_RE.match(text)
            assert rm is not None
            close = '"' + rm.group(1)
            end_idx = src.find(close, pos)
            end_idx = n if end_idx == -1 else end_idx + len(close)
            lit = text + src[pos:end_idx]
            line += lit.count("\n")
            toks.append(Tok("STR", lit, start_line))
            pos = end_idx
        elif kind == "STR":
            toks.append(Tok("STR", text, line))
            line += text.count("\n")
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
            if t.text == open_ch:
                depth += 1
            elif t.text == close_ch:
                depth -= 1
                if depth == 0:
                    return i
            elif open_ch == "<" and t.text in ("(", "[", "{"):
                i = find_matching(toks, i)
        i += 1
    return len(toks) - 1


def is_test_only_cfg(inner: list[Tok]) -> bool:
    if len(inner) < 4 or inner[0].text != "cfg" or inner[1].text != "(":
        return False
    body = inner[2 : find_matching(inner, 1)]
    if len(body) == 1 and body[0].kind == "IDENT" and body[0].text == "test":
        return True
    if len(body) >= 3 and body[0].text == "all" and body[1].text == "(":
        depth = 0
        for tok in body[2 : find_matching(body, 1)]:
            if tok.kind == "PUNCT" and tok.text in ("(", "[", "{"):
                depth += 1
            elif tok.kind == "PUNCT" and tok.text in (")", "]", "}"):
                depth -= 1
            elif depth == 0 and tok.kind == "IDENT" and tok.text == "test":
                return True
    return False


def collect_meta(toks: list[Tok], i: int) -> tuple[int, list[str], bool, bool]:
    docs: list[str] = []
    hidden = cfg_test = False
    n = len(toks)
    while i < n:
        if toks[i].kind == "DOC":
            docs.append(toks[i].text)
            i += 1
        elif toks[i].text == "#" and i + 1 < n and toks[i + 1].text == "[":
            end = find_matching(toks, i + 1)
            inner = toks[i + 2 : end]
            if len(inner) >= 4 and inner[0].text == "doc" and inner[1].text == "(":
                hidden = hidden or any(t.kind == "IDENT" and t.text == "hidden" for t in inner[2 : find_matching(inner, 1)])
            elif len(inner) >= 3 and inner[0].text == "doc" and inner[1].text == "=" and inner[2].kind == "STR":
                s = inner[2].text
                docs.append(s[1:-1].replace('\\"', '"').replace("\\n", " ") if s.startswith('"') else s)
            elif is_test_only_cfg(inner):
                cfg_test = True
            i = end + 1
        elif toks[i].text == "#" and i + 2 < n and toks[i + 1].text == "!" and toks[i + 2].text == "[":
            i = find_matching(toks, i + 2) + 1
        else:
            break
    return i, docs, hidden, cfg_test


def render_tokens(toks: list[Tok]) -> str:
    out, prev = [], None
    for tok in toks:
        if tok.kind == "DOC":
            continue
        t = tok.text
        if prev is not None:
            p = prev.text
            no_space = (
                t in (",", ";", ")", "]", "}", ":", "::", ".", ">") or p in ("(", "[", "{", "::", ".", "<")
                or (t == "<" and prev.kind == "IDENT" and p not in ("impl", "dyn", "where"))
                or (p == "&" and (tok.kind in ("IDENT", "LIFETIME") or t in ("[", "(", "mut")))
                or (prev.kind == "LIFETIME" and t in (">", ",", ")", "]")) or (p == "!" and t in ("(", "[", "{"))
                or (t == "(" and prev.kind == "IDENT" and p in ("Fn", "FnMut", "FnOnce", "fn"))
                or (t == "!" and prev.kind == "IDENT") or (p == "*" and t in ("const", "mut"))
            )
            if not no_space:
                out.append(" ")
        out.append(t)
        prev = tok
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
    if not para:
        return ""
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
                sent = text[: i + 1]
                break
    if len(sent) > 180:
        cut = sent[:177].rsplit(" ", 1)[0]
        if cut.count("`") % 2 == 1: cut = cut[: cut.rfind("`")]
        sent = cut.rstrip(" ,;:-([") + "…"
    return sent


def skip_to(toks: list[Tok], i: int, end: int, stop_on_brace: bool) -> int:
    while i < end:
        t = toks[i]
        if t.kind == "PUNCT":
            if t.text in ("(", "["):
                i = find_matching(toks, i) + 1
                continue
            if t.text == "{":
                next_i = find_matching(toks, i) + 1
                if stop_on_brace:
                    return next_i
                i = next_i
                continue
            if t.text == ";":
                return i + 1
        i += 1
    return end


def is_plain_pub(toks: list[Tok], i: int) -> tuple[bool, int]:
    if i >= len(toks) or toks[i].kind != "IDENT" or toks[i].text != "pub":
        return False, i
    return (False, find_matching(toks, i + 1) + 1) if (i + 1 < len(toks) and toks[i + 1].text == "(") else (True, i + 1)


def collect_clause(toks: list[Tok], j: int, stops: tuple[str, ...]) -> tuple[list[Tok], int]:
    out, n = [], len(toks)
    while j < n and toks[j].text not in stops:
        if toks[j].kind == "PUNCT" and toks[j].text in ("(", "[", "<"):
            b_end = find_matching(toks, j)
            out.extend(toks[j : b_end + 1])
            j = b_end + 1
        else:
            out.append(toks[j])
            j += 1
    return out, j


def parse_impl_target(toks: list[Tok], i: int) -> tuple[str | None, int]:
    n, j = len(toks), i + 1
    if j < n and toks[j].text == "<":
        j = find_matching(toks, j) + 1
    head_start, brace_idx, has_for = j, -1, False
    while j < n:
        t = toks[j]
        if t.kind == "PUNCT" and t.text in ("<", "(", "["):
            j = find_matching(toks, j) + 1
            continue
        if t.kind == "IDENT" and t.text == "for":
            has_for = True
        elif t.text in ("{", ";"):
            brace_idx = j if t.text == "{" else -1
            break
        j += 1
    if brace_idx == -1 or has_for:
        return None, brace_idx if brace_idx != -1 else j
    k, last_ident = head_start, None
    while k < brace_idx and toks[k].text not in ("where", "<"):
        if toks[k].kind == "IDENT":
            last_ident = toks[k].text
        elif toks[k].text != "::":
            return None, brace_idx
        k += 1
    return (last_ident if last_ident in TARGET_SET else None), brace_idx


def parse_fn_item(
    toks: list[Tok], i: int, owner: str, rel: str, docs: list[str], hidden: bool, cfg_test: bool
) -> tuple[Entry | None, int]:
    n = len(toks)
    pub, j = is_plain_pub(toks, i)
    while j < n and toks[j].kind == "IDENT" and toks[j].text in ("const", "async", "unsafe", "extern"):
        j += 2 if toks[j].text == "extern" and j + 1 < n and toks[j + 1].kind == "STR" else 1
    if j + 1 >= n or toks[j].text != "fn" or toks[j + 1].kind != "IDENT":
        return None, skip_to(toks, i, n, True)
    name, fn_line, j, gen_str = toks[j + 1].text, toks[j + 1].line, j + 2, ""
    if j < n and toks[j].text == "<":
        g_end = find_matching(toks, j)
        gen_str, j = render_tokens(toks[j : g_end + 1]), g_end + 1
    if j >= n or toks[j].text != "(":
        return None, skip_to(toks, i, n, True)
    p_end = find_matching(toks, j)
    params_str, j, ret_toks, where_toks = clean_params(toks[j + 1 : p_end]), p_end + 1, [], []
    if j < n and toks[j].text == "->":
        ret_toks, j = collect_clause(toks, j + 1, ("{", ";", "where"))
    if j < n and toks[j].kind == "IDENT" and toks[j].text == "where":
        where_toks, j = collect_clause(toks, j, ("{", ";"))
    next_i = skip_to(toks, j, n, True)
    if not pub or hidden or cfg_test:
        return None, next_i
    ret_str = render_tokens(ret_toks)
    sig = f"{gen_str}{params_str}" + (f" -> {ret_str}" if ret_str and ret_str != "()" else "")
    if where_toks:
        sig += " " + re.sub(r",\s*$", "", render_tokens(where_toks))
    return Entry(owner, name, "fn", sig, extract_summary(docs), rel, fn_line), next_i


def parse_struct_fields(toks: list[Tok], brace_idx: int, owner: str, rel: str) -> tuple[list[Entry], int]:
    end, entries, i = find_matching(toks, brace_idx), [], brace_idx + 1
    while i < end:
        i, docs, hidden, cfg_test = collect_meta(toks, i)
        if i >= end:
            break
        pub, j = is_plain_pub(toks, i)
        if j + 1 >= end or toks[j].kind != "IDENT" or toks[j + 1].text != ":":
            i = j + 1
            continue
        name, f_line = toks[j].text, toks[j].line
        ty_toks, j = collect_clause(toks, j + 2, (",", "}"))
        i = j + 1 if j < end and toks[j].text == "," else j
        if pub and not hidden and not cfg_test:
            entries.append(Entry(owner, name, "field", f": {render_tokens(ty_toks)}", extract_summary(docs), rel, f_line))
    return entries, end + 1


def parse_macro(name: str, body: list[Tok], owner: str, rel: str) -> list[Entry]:
    entries: list[Entry] = []
    n, i = len(body), 0
    if name == "app_setters" and n >= 2 and body[0].text == "@":
        mode, i = body[1].text, 2
        while i < n:
            i, docs, hidden, cfg_test = collect_meta(body, i)
            if i >= n or body[i].kind != "IDENT":
                i = skip_to(body, i, n, False)
                continue
            fn_name, line, i = body[i].text, body[i].line, i + 1
            if mode == "flag":
                sig = "(self) -> Self"
            elif i < n and body[i].text == "(":
                p_end = find_matching(body, i)
                sig, i = f"{clean_params(body[i + 1 : p_end], 'self')} -> Self", p_end + 1
            else:
                i = skip_to(body, i, n, False)
                continue
            i = skip_to(body, i, n, False)
            if not hidden and not cfg_test:
                entries.append(Entry(owner, fn_name, "fn", sig, extract_summary(docs), rel, line))
    elif name == "el_setter_pairs":
        while i < n:
            i, docs, hidden, cfg_test = collect_meta(body, i)
            if i >= n or body[i].text != "[":
                i = skip_to(body, i, n, False)
                continue
            i = find_matching(body, i) + 1
            if i + 1 >= n or body[i].kind != "IDENT" or body[i + 1].text != "/":
                i = skip_to(body, i, n, False)
                continue
            fn1, line1 = body[i].text, body[i].line
            i, s_docs, s_hidden, s_cfg = collect_meta(body, i + 2)
            if i + 1 >= n or body[i].kind != "IDENT" or body[i + 1].text != "(":
                i = skip_to(body, i, n, False)
                continue
            fn2, line2, p_end = body[i].text, body[i].line, find_matching(body, i + 1)
            p_toks, i = body[i + 2 : p_end], skip_to(body, p_end + 1, n, False)
            if not hidden and not cfg_test:
                entries.append(Entry(owner, fn1, "fn", f"{clean_params(p_toks, 'self')} -> Self", extract_summary(docs), rel, line1))
            if not s_hidden and not s_cfg:
                s_sum = extract_summary(s_docs) if s_docs else f"`El::{fn1}` in place."
                entries.append(Entry(owner, fn2, "fn", f"{clean_params(p_toks, '&mut self')} -> &mut Self", s_sum, rel, line2))
    elif name in ("el_cold_setters", "el_handler_setters"):
        while i < n:
            i, docs, hidden, cfg_test = collect_meta(body, i)
            if i >= n or body[i].text != "[":
                i = skip_to(body, i, n, False)
                continue
            i = find_matching(body, i) + 1
            if i >= n or body[i].kind != "IDENT":
                i = skip_to(body, i, n, False)
                continue
            fn_name, line, gen, i = body[i].text, body[i].line, "", i + 1
            if i < n and body[i].text == "<":
                g_end = find_matching(body, i)
                gen, i = f"<{render_tokens(body[i + 1 : g_end])}: 'static>", g_end + 1
            if i >= n or body[i].text != "(":
                i = skip_to(body, i, n, False)
                continue
            p_end = find_matching(body, i)
            sig, i = f"{gen}{clean_params(body[i + 1 : p_end], 'self')} -> Self", skip_to(body, p_end + 1, n, False)
            if not hidden and not cfg_test:
                entries.append(Entry(owner, fn_name, "fn", sig, extract_summary(docs), rel, line))
    elif name == "live_binding_setters":
        while i < n:
            i, docs, hidden, cfg_test = collect_meta(body, i)
            if i + 1 >= n or body[i].kind != "IDENT" or body[i + 1].text != "(":
                i = skip_to(body, i, n, False)
                continue
            fn_name, line, p_end = body[i].text, body[i].line, find_matching(body, i + 1)
            ty_toks, _ = collect_clause(body, i + 2, ("=>", ")"))
            i = skip_to(body, p_end + 1, n, False)
            if not hidden and not cfg_test:
                entries.append(Entry(owner, fn_name, "fn", f"(self, value: impl Into<Binding<{render_tokens(ty_toks)}>>) -> Self", extract_summary(docs), rel, line))
    elif name == "canvas_handlers":
        while i < n:
            i, docs, hidden, cfg_test = collect_meta(body, i)
            if i + 1 >= n or body[i].kind != "IDENT" or body[i + 1].kind != "IDENT":
                i = skip_to(body, i, n, False)
                continue
            kind, fn_name, line, j = body[i].text, body[i + 1].text, body[i + 1].line, i + 2
            while j < n and body[j].text != ":":
                j += 1
            ev_toks, j = collect_clause(body, j + 1, (";",))
            i, ev = min(j + 1, n), render_tokens(ev_toks)
            sig = f"<S: 'static>(self, f: impl Fn(&mut S, {ev}, &mut Tx) -> bool + 'static) -> Self" if kind == "state" else f"(self, f: impl Fn({ev}, &mut Tx) -> bool + 'static) -> Self"
            if not hidden and not cfg_test:
                entries.append(Entry(owner, fn_name, "fn", sig, extract_summary(docs), rel, line))
    elif name == "cx_core_forwarders" and n >= 2 and body[0].text == "@":
        recv, i = ("&self" if body[1].text == "ref" else "&mut self"), 2
        while i < n:
            i, docs, hidden, cfg_test = collect_meta(body, i)
            if i >= n:
                break
            pub, j = is_plain_pub(body, i)
            if j + 2 >= n or body[j].text != "fn" or body[j + 1].kind != "IDENT" or body[j + 2].text != "(":
                i = skip_to(body, i, n, False)
                continue
            fn_name, line, p_end = body[j + 1].text, body[j + 1].line, find_matching(body, j + 2)
            params_str, j, ret_toks = clean_params(body[j + 3 : p_end], recv), p_end + 1, []
            if j < n and body[j].text == "->":
                ret_toks, j = collect_clause(body, j + 1, (";",))
            i = skip_to(body, j, n, False)
            if pub and not hidden and not cfg_test:
                ret_str = render_tokens(ret_toks)
                entries.append(Entry(owner, fn_name, "fn", f"{params_str} -> {ret_str}" if ret_str and ret_str != "()" else params_str, extract_summary(docs), rel, line))
    return entries


def parse_impl_block(toks: list[Tok], brace_idx: int, owner: str, rel: str, warnings: list[str]) -> tuple[list[Entry], int]:
    end, entries, i = find_matching(toks, brace_idx), [], brace_idx + 1
    while i < end:
        i, docs, hidden, cfg_test = collect_meta(toks, i)
        if i >= end:
            break
        j, macro_ident = i, None
        while j < end and toks[j].kind == "IDENT":
            macro_ident, j = toks[j].text, j + 1
            if j < end and toks[j].text == "::":
                j += 1
            else:
                break
        if macro_ident and j + 1 < end and toks[j].text == "!" and toks[j + 1].text in ("{", "(", "["):
            m_end = find_matching(toks, j + 1)
            next_i = m_end + 2 if m_end + 1 < end and toks[m_end + 1].text == ";" else m_end + 1
            if not cfg_test and not hidden:
                if macro_ident in KNOWN_MACROS:
                    entries.extend(parse_macro(macro_ident, toks[j + 2 : m_end], owner, rel))
                else:
                    warnings.append(f"{rel}:{toks[i].line}: unhandled macro `{macro_ident}!` in `impl {owner}`")
            i = next_i
            continue
        entry, next_i = parse_fn_item(toks, i, owner, rel, docs, hidden, cfg_test)
        if entry is not None:
            entries.append(entry)
        i = max(next_i, i + 1)
    return entries, end + 1


def parse_file(path: Path, rel: str, warnings: list[str]) -> list[Entry]:
    src = path.read_text(encoding="utf-8")
    if not any(t in src for t in TARGET_TYPES):
        return []
    toks, entries, i = tokenize(src), [], 0
    n = len(toks)
    while i < n:
        i, _, hidden, cfg_test = collect_meta(toks, i)
        if i >= n:
            break
        if cfg_test:
            i = skip_to(toks, i, n, True)
            continue
        pub, after_pub = is_plain_pub(toks, i)
        if pub and not hidden and after_pub + 1 < n and toks[after_pub].text == "struct" and toks[after_pub + 1].text == "AppSpec":
            j = after_pub + 2
            while j < n and toks[j].text not in ("{", ";"):
                j = find_matching(toks, j) + 1 if toks[j].text in ("(", "[", "<") else j + 1
            if j < n and toks[j].text == "{":
                f_entries, i = parse_struct_fields(toks, j, "AppSpec", rel)
                entries.extend(f_entries)
                continue
        if toks[i].kind == "IDENT" and toks[i].text == "impl":
            owner, brace_idx = parse_impl_target(toks, i)
            if owner is not None and not hidden and brace_idx < n and toks[brace_idx].text == "{":
                m_entries, i = parse_impl_block(toks, brace_idx, owner, rel, warnings)
                entries.extend(m_entries)
                continue
            i = skip_to(toks, i, n, True)
            continue
        if toks[i].kind == "IDENT" and toks[i].text == "mod":
            j = i + 2 if i + 1 < n and toks[i + 1].kind == "IDENT" else i + 1
            if j < n and toks[j].text == "{":
                i = j + 1
                continue
        i = i + 1 if toks[i].text == "}" else skip_to(toks, i, n, True)
    return entries


def generate_index(repo_root: Path) -> tuple[str, list[str]]:
    entries, warnings = [], []
    for path in sorted((repo_root / "crates" / "rune" / "src").rglob("*.rs")):
        rel = path.relative_to(repo_root).as_posix()
        if not TEST_FILE_RE.search(rel):
            entries.extend(parse_file(path, rel, warnings))
    by_key: dict[tuple[str, str, str, str], Entry] = {}
    for e in sorted(entries, key=lambda x: (x.owner, x.kind, x.name, x.rel_path, x.line)):
        k = (e.owner, e.kind, e.name, e.signature)
        if k not in by_key or (not by_key[k].summary and e.summary):
            by_key[k] = e
    grouped: dict[str, list[Entry]] = {t: [] for t in TARGET_TYPES}
    for e in by_key.values():
        grouped[e.owner].append(e)
    for t in TARGET_TYPES:
        grouped[t].sort(key=lambda x: (0 if x.kind == "field" else 1, x.name, x.rel_path, x.line))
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
        "builder, setter, handler, and forwarder methods). Search with e.g.",
        "`rg on_input_change docs/api-index.md`.",
        "",
    ]
    for t in TARGET_TYPES:
        items = grouped[t]
        lines.extend([f"## {t} ({len(items)})", "", *(item.format_line() for item in items), ""])
    return "\n".join(lines), warnings


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Generate or check docs/api-index.md.")
    parser.add_argument("--check", action="store_true", help="Exit non-zero if docs/api-index.md is out of date.")
    parser.add_argument("--repo", type=Path, default=Path(__file__).resolve().parent.parent)
    parser.add_argument("--out", type=Path, default=None)
    args = parser.parse_args(argv)
    repo_root = args.repo.resolve()
    out_path = args.out or (repo_root / "docs" / "api-index.md")
    content, warnings = generate_index(repo_root)
    for w in warnings:
        print(f"warning: {w}", file=sys.stderr)
    if args.check:
        if not out_path.exists() or out_path.read_text(encoding="utf-8").replace("\r\n", "\n") != content:
            print(f"{out_path.name} is missing or out of date; run `python3 scripts/gen-api-index.py`.", file=sys.stderr)
            return 1
        return 0
    out_path.parent.mkdir(parents=True, exist_ok=True)
    out_path.write_text(content, encoding="utf-8", newline="\n")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())