#!/usr/bin/env python3
"""Zero-dependency WebAssembly section + name-section size analyzer fallback for scripts/web-build.sh."""

import gzip
import json
import pathlib
import re
import shutil
import subprocess
import sys

SECTION_NAMES = {
    0: "custom", 1: "type", 2: "import", 3: "function", 4: "table", 5: "memory",
    6: "global", 7: "export", 8: "start", 9: "element", 10: "code", 11: "data",
    12: "datacount", 13: "tag",
}

# Crates that make up Rune's `text-full` shaping, font, layout, and rasterization stack.
# Shared runtime crates (such as `rune_core`, `rune_image`, `rune_paint`, and `rune_svg`) are
# excluded so the subtotal reflects text-stack code specifically.
TEXT_FULL_CRATES = frozenset({
    "rune_font",
    "rune_justify",
    "rune_text",
    "rune_text_fonts",
    "rune_text_raster",
    "rune_text_types",
    "rune_unicode",
})


def read_u32(buf: bytes, pos: int, end: int) -> tuple[int, int]:
    val = shift = 0
    for i in range(5):
        if pos >= end:
            raise ValueError(f"Truncated WebAssembly LEB128 at offset {pos}")
        byte = buf[pos]
        pos += 1
        if i == 4 and (byte & 0xF0):
            raise ValueError(f"Malformed WebAssembly LEB128 (u32 overflow) at offset {pos - 1}")
        val |= (byte & 0x7F) << shift
        if not (byte & 0x80):
            return val, pos
        shift += 7
    raise ValueError("Malformed WebAssembly LEB128 (>5 bytes)")


def skip_leb(buf: bytes, pos: int, end: int, max_bytes: int = 10) -> int:
    for _ in range(max_bytes):
        if pos >= end:
            raise ValueError(f"Truncated WebAssembly LEB128 at offset {pos}")
        byte = buf[pos]
        pos += 1
        if not (byte & 0x80):
            return pos
    raise ValueError(f"Malformed WebAssembly LEB128 (>{max_bytes} bytes)")


def validate_header(buf: bytes) -> None:
    if len(buf) < 8 or buf[:8] != b"\x00asm\x01\x00\x00\x00":
        raise ValueError("Invalid WebAssembly binary header")


def skip_val_type(buf: bytes, pos: int, end: int) -> int:
    if pos >= end:
        raise ValueError(f"Truncated WebAssembly value type at offset {pos}")
    tag = buf[pos]
    pos += 1
    if tag in (0x63, 0x64):
        return skip_leb(buf, pos, end, 5)
    return pos


def skip_limits(buf: bytes, pos: int, end: int) -> int:
    if pos >= end:
        raise ValueError(f"Truncated WebAssembly limits at offset {pos}")
    flags = buf[pos]
    pos += 1
    max_leb = 10 if (flags & 0x04) else 5
    pos = skip_leb(buf, pos, end, max_leb)
    if flags & 0x01:
        pos = skip_leb(buf, pos, end, max_leb)
    return pos


def strip_name_section(buf: bytes) -> bytes:
    validate_header(buf)
    out = bytearray(buf[:8])
    pos, n = 8, len(buf)
    while pos < n:
        start = pos
        sid = buf[pos]
        pos += 1
        size, payload_start = read_u32(buf, pos, n)
        payload_end = payload_start + size
        if payload_end > n:
            raise ValueError(f"Truncated WebAssembly section {sid} at offset {start}")
        drop = False
        if sid == 0:
            nlen, nstart = read_u32(buf, payload_start, payload_end)
            if nstart + nlen > payload_end:
                raise ValueError("Truncated WebAssembly custom section name")
            drop = buf[nstart : nstart + nlen] == b"name"
        if not drop:
            out += buf[start:payload_end]
        pos = payload_end
    return bytes(out)


def parse_wasm(buf: bytes) -> dict:
    validate_header(buf)
    sections, bodies, func_names, data_ranges = [], [], {}, []
    imported_funcs = data_bytes = code_bytes = 0
    has_name = False
    pos, n = 8, len(buf)
    while pos < n:
        start = pos
        sid = buf[pos]
        pos += 1
        size, ps = read_u32(buf, pos, n)
        pe = ps + size
        if pe > n:
            raise ValueError(f"Truncated WebAssembly section {sid} at offset {start}")
        cname = None
        if sid == 0:
            nl, ns = read_u32(buf, ps, pe)
            if ns + nl > pe:
                raise ValueError("Truncated WebAssembly custom section name")
            cname = buf[ns : ns + nl].decode("utf-8", "replace")
            if cname == "name":
                has_name = True
                q = ns + nl
                while q < pe:
                    sub = buf[q]
                    q += 1
                    ssz, ss = read_u32(buf, q, pe)
                    se = ss + ssz
                    if se > pe:
                        raise ValueError(f"Truncated WebAssembly name subsection {sub}")
                    if sub == 1:
                        cnt, r = read_u32(buf, ss, se)
                        for _ in range(cnt):
                            idx, r = read_u32(buf, r, se)
                            fl, r = read_u32(buf, r, se)
                            if r + fl > se:
                                raise ValueError("Truncated WebAssembly function name")
                            func_names[idx] = buf[r : r + fl].decode("utf-8", "replace")
                            r += fl
                    q = se
        elif sid == 2:
            cnt, q = read_u32(buf, ps, pe)
            for _ in range(cnt):
                ml, ms = read_u32(buf, q, pe)
                q = ms + ml
                if q > pe:
                    raise ValueError(f"Truncated WebAssembly import module name at offset {ms}")
                fl, fs = read_u32(buf, q, pe)
                q = fs + fl
                if q >= pe:
                    raise ValueError(f"Truncated WebAssembly import field at offset {fs}")
                kind = buf[q]
                q += 1
                if kind == 0x00:
                    imported_funcs += 1
                    _, q = read_u32(buf, q, pe)
                elif kind == 0x01:
                    q = skip_limits(buf, skip_val_type(buf, q, pe), pe)
                elif kind == 0x02:
                    q = skip_limits(buf, q, pe)
                elif kind == 0x03:
                    q = skip_val_type(buf, q, pe)
                    if q >= pe:
                        raise ValueError(f"Truncated WebAssembly global mutability at offset {q}")
                    q += 1
                elif kind == 0x04:
                    if q >= pe:
                        raise ValueError(f"Truncated WebAssembly tag attribute at offset {q}")
                    _, q = read_u32(buf, q + 1, pe)
                else:
                    raise ValueError(f"Unknown WebAssembly import kind 0x{kind:x} at offset {q - 1}")
        elif sid == 10:
            code_bytes += pe - start
            cnt, q = read_u32(buf, ps, pe)
            for i in range(cnt):
                es = q
                bsz, bs = read_u32(buf, q, pe)
                q = bs + bsz
                if q > pe:
                    raise ValueError(f"Truncated WebAssembly code body {i}")
                bodies.append((i, q - es))
        elif sid == 11:
            data_bytes += pe - start
            data_ranges.append((ps, pe))
        sec_name = f"custom:{cname}" if cname is not None else SECTION_NAMES.get(sid, f"section_{sid}")
        sections.append((sid, sec_name, pe - start))
        pos = pe
    return {
        "sections": sections, "imported": imported_funcs, "bodies": bodies,
        "func_names": func_names, "data_bytes": data_bytes, "data_ranges": data_ranges,
        "code_bytes": code_bytes, "has_name": has_name,
    }


_LEGACY_ESCAPES = (
    ("$SP$", "@"),
    ("$BP$", "*"),
    ("$RF$", "&"),
    ("$LT$", "<"),
    ("$GT$", ">"),
    ("$LP$", "("),
    ("$RP$", ")"),
    ("$C$", ","),
)
_LEGACY_UNICODE_RE = re.compile(r"\$u([0-9a-fA-F]{2,6})\$")
_V0_CRATE_DISAMBIGUATOR_RE = re.compile(r"([A-Za-z_][A-Za-z0-9_]*)\[[0-9a-f]{1,16}\](?=::)")
_TYPE_PREFIX_RE = re.compile(
    r"^(?:#\[splat\]\s+|&(?:'[A-Za-z0-9_]+\s+)?(?:mut\s+)?|\*(?:const|mut)\s+|(?:dyn|impl)\s+|for<[^>]*>\s+|[\[(]\s*)+"
)


def _decode_legacy_unicode(m: re.Match[str]) -> str:
    cp = int(m.group(1), 16)
    return chr(cp) if cp <= 0x10FFFF else m.group(0)


def _read_v0_base62(s: str, pos: int) -> tuple[int, int] | None:
    n = len(s)
    if pos >= n:
        return None
    if s[pos] == "_":
        return (0, pos + 1)
    val = 0
    cur = pos
    while cur < n and s[cur] != "_":
        code = ord(s[cur])
        if 48 <= code <= 57:
            digit = code - 48
        elif 97 <= code <= 122:
            digit = 10 + (code - 97)
        elif 65 <= code <= 90:
            digit = 36 + (code - 65)
        else:
            return None
        val = val * 62 + digit
        cur += 1
    return (val + 1, cur + 1) if cur < n and s[cur] == "_" else None


def _read_v0_ident(s: str, pos: int) -> tuple[str, int] | None:
    n = len(s)
    cur = pos
    if cur < n and s[cur] == "s":
        dis = _read_v0_base62(s, cur + 1)
        if dis is None:
            return None
        cur = dis[1]
    if cur < n and s[cur] == "u":
        cur += 1
    len_start = cur
    while cur < n and 48 <= ord(s[cur]) <= 57:
        cur += 1
    if cur == len_start:
        return None
    ln = int(s[len_start:cur])
    if cur < n and s[cur] == "_":
        cur += 1
    if cur + ln > n:
        return None
    return (s[cur : cur + ln], cur + ln)


def _demangle_v0_rust(raw: str) -> str | None:
    if not raw.startswith("_R"):
        return None
    body = raw[2:]
    if not body or body[0].isdigit():
        return None

    def parse_path(pos: int, depth: int) -> tuple[str, int] | None:
        if depth > 32 or pos >= len(body):
            return None
        tag = body[pos]
        pos += 1
        if tag == "C":
            ident = _read_v0_ident(body, pos)
            return ident if ident is not None else None
        if tag == "N":
            if pos >= len(body):
                return None
            ns = body[pos]
            pos += 1
            parent = parse_path(pos, depth + 1)
            if parent is None:
                return None
            ident = _read_v0_ident(body, parent[1])
            if ident is None:
                return None
            if ns == "C":
                leaf = "{closure}"
            elif ns == "S":
                leaf = f"{{shim:{ident[0]}}}"
            else:
                leaf = ident[0]
            text = f"{parent[0]}::{leaf}" if leaf else parent[0]
            return (text, ident[1])
        if tag in ("I", "M"):
            return parse_path(pos, depth + 1)
        if tag == "B":
            ref = _read_v0_base62(body, pos)
            if ref is None or ref[0] >= pos - 1:
                return None
            target = parse_path(ref[0], depth + 1)
            return (target[0], ref[1]) if target is not None else None
        return None

    parsed = parse_path(0, 0)
    if parsed is not None and parsed[0]:
        return parsed[0]

    m = re.search(r"C(?:s[0-9a-zA-Z]*_)?(?:u)?([1-9]\d*)_?([A-Za-z_][A-Za-z0-9_]*)", body)
    if m:
        ln = int(m.group(1))
        ident = m.group(2)[:ln]
        if len(ident) == ln:
            return f"{ident}::{raw}"
    return None


def _match_char_literal_end(s: str, i: int) -> int:
    n = len(s)
    if i + 2 >= n:
        return -1
    if s[i + 1] == "\\":
        nxt = s[i + 2]
        if nxt == "x":
            if i + 5 < n and re.fullmatch(r"[0-9a-fA-F]{2}", s[i + 3 : i + 5]) and s[i + 5] == "'":
                return i + 5
            return -1
        if nxt == "u" and i + 3 < n and s[i + 3] == "{":
            close_brace = s.find("}", i + 4)
            if close_brace > i + 4 and close_brace - (i + 4) <= 8 and close_brace + 1 < n and s[close_brace + 1] == "'":
                return close_brace + 1
            return -1
        return i + 3 if i + 3 < n and s[i + 3] == "'" else -1
    if s[i + 1] == "'":
        return -1
    return i + 2 if s[i + 2] == "'" else -1


def _strip_v0_crate_disambiguators(s: str) -> str:
    if "[" not in s:
        return s
    if '"' not in s and "'" not in s:
        return _V0_CRATE_DISAMBIGUATOR_RE.sub(r"\1", s)
    parts: list[str] = []
    seg_start = 0
    i = 0
    n = len(s)
    while i < n:
        ch = s[i]
        if ch == '"':
            if i > seg_start:
                parts.append(_V0_CRATE_DISAMBIGUATOR_RE.sub(r"\1", s[seg_start:i]))
            lit_start = i
            i += 1
            while i < n:
                if s[i] == "\\":
                    i += 2
                    continue
                if s[i] == '"':
                    i += 1
                    break
                i += 1
            parts.append(s[lit_start:i])
            seg_start = i
            continue
        if ch == "'":
            end = _match_char_literal_end(s, i)
            if end > i:
                if i > seg_start:
                    parts.append(_V0_CRATE_DISAMBIGUATOR_RE.sub(r"\1", s[seg_start:i]))
                parts.append(s[i : end + 1])
                i = end + 1
                seg_start = i
                continue
        i += 1
    if seg_start < n:
        parts.append(_V0_CRATE_DISAMBIGUATOR_RE.sub(r"\1", s[seg_start:]))
    return "".join(parts)


def demangle(sym: str) -> str:
    if not sym:
        return "<unnamed>"
    out: str | None = None
    if sym.startswith(("_ZN", "ZN")) and sym.endswith("E"):
        p = 3 if sym.startswith("_ZN") else 2
        end = len(sym) - 1
        parts = []
        while p < end:
            a = p
            while p < end and sym[p].isdigit():
                p += 1
            if p == a:
                parts = []
                break
            ln = int(sym[a:p])
            if p + ln > end:
                parts = []
                break
            parts.append(sym[p : p + ln])
            p += ln
        if parts:
            if re.fullmatch(r"h[0-9a-f]{16}", parts[-1]):
                parts.pop()
            decoded_parts = []
            for x in parts:
                s = x[1:] if x.startswith("_$") else x
                for k, v in _LEGACY_ESCAPES:
                    if k in s:
                        s = s.replace(k, v)
                s = _LEGACY_UNICODE_RE.sub(_decode_legacy_unicode, s)
                decoded_parts.append(s.replace("..", "::"))
            out = "::".join(decoded_parts)
    if out is None:
        out = _demangle_v0_rust(sym)
    if out is None:
        out = re.sub(r"::h[0-9a-f]{16}$", "", sym)
    return _strip_v0_crate_disambiguators(out)


def _find_matching_angle(s: str) -> tuple[int, int] | None:
    if not s.startswith("<"):
        return None
    depth = 0
    top_as_idx = -1
    i = 0
    n = len(s)
    while i < n:
        ch = s[i]
        if ch == '"':
            i += 1
            while i < n:
                if s[i] == "\\":
                    i += 2
                    continue
                if s[i] == '"':
                    break
                i += 1
            i += 1
            continue
        if ch == "'":
            end = _match_char_literal_end(s, i)
            if end > i:
                i = end + 1
                continue
        if ch == "<":
            depth += 1
        elif ch == ">" and (i == 0 or s[i - 1] != "-"):
            depth -= 1
            if depth == 0:
                return (i, top_as_idx)
        elif depth == 1 and top_as_idx < 0 and s.startswith(" as ", i):
            top_as_idx = i
        i += 1
    return None


def _first_crate_from_type_expr(expr: str, depth: int = 0) -> str | None:
    if depth > 8:
        return None
    cleaned = _TYPE_PREFIX_RE.sub("", expr.strip()).strip()
    if cleaned.startswith("<"):
        return _extract_crate_from_angle(cleaned, depth + 1)
    m = re.match(r"^([A-Za-z_][A-Za-z0-9_]*)::", cleaned)
    return m.group(1) if m else None


def _extract_crate_from_angle(s: str, depth: int = 0) -> str | None:
    if depth > 8:
        return None
    matched = _find_matching_angle(s)
    if matched is None or matched[0] <= 1:
        return None
    close_idx, top_as_idx = matched
    if top_as_idx > 1:
        lhs = _first_crate_from_type_expr(s[1:top_as_idx], depth)
        if lhs:
            return lhs
        rhs = _first_crate_from_type_expr(s[top_as_idx + 4 : close_idx], depth)
        if rhs:
            return rhs
        return None
    return _first_crate_from_type_expr(s[1:close_idx], depth)


def crate_of(sym: str) -> str:
    if not sym or sym == "<unnamed>":
        return "<unnamed>"
    d = demangle(sym)
    if d.startswith("<"):
        from_angle = _extract_crate_from_angle(d, 0)
        if from_angle:
            return from_angle
    m = re.match(r"^([A-Za-z_][A-Za-z0-9_]*)::", d)
    if m:
        return m.group(1)
    if d.startswith(("__wbindgen_", "__wbg_", "wasm_bindgen")):
        return "wasm_bindgen"
    if d.startswith("__") or d in ("memcpy", "memset", "memmove", "memcmp", "rust_eh_personality"):
        return "<runtime>"
    return "<extern>"


_PANIC_SYMBOL_PREFIXES = (
    "core::panicking::",
    "core::panic::",
    "std::panicking::",
    "std::panic::",
    "std::sys::backtrace::",
    "std::backtrace::",
    "panic_abort::",
    "panic_unwind::",
    "core::option::expect_failed",
    "core::result::unwrap_failed",
    "core::slice::index::slice_index_",
    "core::slice::index::slice_start_index_",
    "core::slice::index::slice_end_index_",
    "core::cell::panic_already_",
    "alloc::raw_vec::handle_error",
    "alloc::alloc::handle_alloc_error",
    "rust_begin_unwind",
    "rust_panic",
    "__rust_start_panic",
    "__rust_panic_cleanup",
)
_PANIC_SYMBOL_SUBSTRINGS = (
    "::panic_hook::",
    "::panic_fmt",
    "::panic_display",
    "::panic_bounds_check",
    "::panic_const::",
)
_DEBUG_FMT_SUBSTRINGS = (
    " as core::fmt::Debug>::",
    " as std::fmt::Debug>::",
    "core::fmt::builders::Debug",
    "core::fmt::Formatter::debug_",
)
_FMT_SYMBOL_PREFIXES = ("core::fmt::", "alloc::fmt::", "std::fmt::")
_FMT_SYMBOL_SUBSTRINGS = (
    " as core::fmt::",
    " as std::fmt::",
    " as alloc::fmt::",
    "<core::fmt::",
    "<alloc::fmt::",
    "<std::fmt::",
)
_SOURCE_PATH_ROOT_PREFIXES = (
    "/rustc/", "/cargo/", "/rune/", "/home/",
    "crates/", "examples/", "tools/", "library/",
)


def classify_panic_fmt_symbol(name: str) -> str | None:
    if not name or name == "<unnamed>":
        return None
    if name.startswith(_PANIC_SYMBOL_PREFIXES):
        return "panic"
    if any(s in name for s in _PANIC_SYMBOL_SUBSTRINGS):
        return "panic"
    if any(s in name for s in _DEBUG_FMT_SUBSTRINGS):
        return "debug_fmt"
    if name.startswith(_FMT_SYMBOL_PREFIXES):
        return "fmt"
    if any(s in name for s in _FMT_SYMBOL_SUBSTRINGS):
        return "fmt"
    return None


def _is_path_byte(b: int) -> bool:
    return (
        (65 <= b <= 90)
        or (97 <= b <= 122)
        or (48 <= b <= 57)
        or b in (95, 45, 46, 47, 92, 43)
    )


def _is_file_stem_byte(b: int) -> bool:
    return (65 <= b <= 90) or (97 <= b <= 122) or (48 <= b <= 57) or b in (95, 45)


def _is_rune_source_path(norm: str) -> bool:
    return (
        norm.startswith("crates/rune")
        or "/crates/rune" in norm
        or norm.startswith(("/rune/", "rune/", "rune-"))
    )


def scan_source_paths(data_payloads: list[bytes], data_bytes: int = 0) -> dict:
    count = total_bytes = rune_count = rune_bytes = 0
    unique: set[str] = set()
    for chunk in data_payloads:
        prev_end = 0
        pos = 0
        while True:
            i = chunk.find(b".rs", pos)
            if i < 0:
                break
            if i <= prev_end or not _is_file_stem_byte(chunk[i - 1]):
                pos = i + 1
                continue
            start = i
            has_sep = False
            while start > prev_end and (i - start) < 256 and _is_path_byte(chunk[start - 1]):
                start -= 1
                if chunk[start] in (47, 92):
                    has_sep = True
            if not has_sep:
                pos = i + 1
                continue
            end = i + 3
            cand = chunk[start:end].decode("ascii", "replace")
            norm = cand.replace("\\", "/") if "\\" in cand else cand
            if not norm.startswith(("/", "./", "../")) and not norm.startswith(_SOURCE_PATH_ROOT_PREFIXES):
                first_slash = norm.find("/")
                trim_at = -1
                for prefix in _SOURCE_PATH_ROOT_PREFIXES:
                    idx = norm.find(prefix)
                    if 0 < idx <= first_slash and (trim_at < 0 or idx < trim_at):
                        trim_at = idx
                if trim_at > 0:
                    cand = cand[trim_at:]
                    norm = norm[trim_at:]
            count += 1
            total_bytes += len(cand)
            unique.add(cand)
            if _is_rune_source_path(norm):
                rune_count += 1
                rune_bytes += len(cand)
            prev_end = end
            pos = end
    return {
        "count": count,
        "unique_count": len(unique),
        "bytes": total_bytes,
        "rune_count": rune_count,
        "rune_bytes": rune_bytes,
        "share": total_bytes / data_bytes if data_bytes else 0,
    }


def brotli_size(data: bytes) -> int | None:
    try:
        import brotli  # type: ignore
        return len(brotli.compress(data, quality=11))
    except Exception:
        pass
    if shutil.which("brotli"):
        r = subprocess.run(["brotli", "-q", "11", "-c"], input=data, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
        if r.returncode == 0:
            return len(r.stdout)
    return None


def gzip_size(data: bytes) -> int:
    return len(gzip.compress(data, compresslevel=9, mtime=0))


def transfer_size(data: bytes, metric: str | None = None) -> tuple[str, int, int] | None:
    raw = len(data)
    if metric == "gzip":
        return ("gzip", gzip_size(data), raw)
    if metric == "brotli":
        br = brotli_size(data)
        return ("brotli", br, raw) if br is not None else None
    if metric is not None:
        raise ValueError(f"invalid --metric: {metric} (expected brotli or gzip)")
    br = brotli_size(data)
    if br is not None:
        return ("brotli", br, raw)
    return ("gzip", gzip_size(data), raw)


def _validate_safe_filename(name: object) -> str:
    if (
        not isinstance(name, str)
        or not name
        or "/" in name
        or "\\" in name
        or name in (".", "..")
        or ".." in name
    ):
        raise ValueError(f"Unsafe filename in split manifest: {name!r}")
    return name


def _measure_chunk_entry(entry: dict, manifest_dir: pathlib.Path) -> dict:
    file_name = _validate_safe_filename(entry.get("file"))
    full_path = manifest_dir / file_name
    raw = entry.get("raw_bytes") if isinstance(entry.get("raw_bytes"), int) else 0
    gz = None
    br = entry.get("brotli_bytes") if isinstance(entry.get("brotli_bytes"), int) else None
    if full_path.is_file():
        data = full_path.read_bytes()
        raw = len(data)
        gz = len(gzip.compress(data, mtime=0))
        measured_br = brotli_size(data)
        if measured_br is not None:
            br = measured_br
    imports = [str(x) for x in entry.get("imports", [])] if isinstance(entry.get("imports"), list) else []
    split_points = [str(x) for x in entry.get("split_points", [])] if isinstance(entry.get("split_points"), list) else []
    return {
        "name": str(entry.get("name") or file_name),
        "file": file_name,
        "hash": entry.get("hash") if isinstance(entry.get("hash"), str) else None,
        "imports": imports,
        "split_points": split_points,
        "sizes": {"raw": raw, "gzip": gz, "brotli": br},
    }


def analyze_split_manifest(manifest_path: str, main_report: dict) -> dict:
    mpath = pathlib.Path(manifest_path)
    manifest = json.loads(mpath.read_text(encoding="utf-8"))
    if not isinstance(manifest, dict):
        raise ValueError(f"Invalid split manifest in {manifest_path}: root must be an object")
    chunks_raw = manifest.get("chunks")
    if not isinstance(chunks_raw, list):
        raise ValueError(f"Invalid split manifest in {manifest_path}: missing chunks array")
    manifest_dir = mpath.parent
    main_obj = manifest.get("main") if isinstance(manifest.get("main"), dict) else {}
    main_file = _validate_safe_filename(main_obj["file"]) if isinstance(main_obj.get("file"), str) else pathlib.Path(main_report["file"]).name
    main_br = main_report["sizes"]["brotli"]
    if main_br is None and isinstance(main_obj.get("brotli_bytes"), int):
        main_br = main_obj["brotli_bytes"]
    main_entry = {
        "name": "main",
        "file": main_file,
        "hash": main_obj.get("hash") if isinstance(main_obj.get("hash"), str) else None,
        "sizes": {
            "raw": main_report["sizes"]["raw"],
            "gzip": main_report["sizes"]["gzip"],
            "brotli": main_br,
        },
    }
    shared_raw = manifest.get("shared")
    shared_entry = None
    if isinstance(shared_raw, dict):
        shared_copy = dict(shared_raw)
        shared_copy.setdefault("name", "shared")
        shared_entry = _measure_chunk_entry(shared_copy, manifest_dir)
    chunks = [_measure_chunk_entry(item, manifest_dir) for item in chunks_raw]
    all_mods = [main_entry] + ([shared_entry] if shared_entry is not None else []) + chunks
    total_raw = sum(m["sizes"]["raw"] for m in all_mods)
    total_gz = sum(m["sizes"]["gzip"] for m in all_mods) if all(m["sizes"]["gzip"] is not None for m in all_mods) else None
    total_br = sum(m["sizes"]["brotli"] for m in all_mods) if all(m["sizes"]["brotli"] is not None for m in all_mods) else None
    return {
        "build_id": manifest.get("build_id") if isinstance(manifest.get("build_id"), str) else None,
        "manifest": manifest_path,
        "main": main_entry,
        "shared": shared_entry,
        "chunks": chunks,
        "totals": {
            "module_count": len(all_mods),
            "raw": total_raw,
            "gzip": total_gz,
            "brotli": total_br,
        },
    }


def main(argv: list[str]) -> int:
    if len(argv) >= 3 and argv[0] == "--strip-name":
        raw = pathlib.Path(argv[1]).read_bytes()
        try:
            stripped = strip_name_section(raw)
        except ValueError as err:
            sys.stderr.write(f"error: {err}\n")
            return 1
        pathlib.Path(argv[2]).write_bytes(stripped)
        return 0
    if len(argv) >= 2 and argv[0] == "--brotli-size":
        strip_flag = False
        file_arg = None
        for tok in argv[1:]:
            if tok == "--strip":
                strip_flag = True
            elif file_arg is None:
                file_arg = tok
            else:
                sys.stderr.write(f"unknown option: {tok}\n")
                return 2
        if not file_arg:
            sys.stderr.write("usage: wasm-size-report.py --brotli-size [--strip] FILE\n")
            return 2
        data = pathlib.Path(file_arg).read_bytes()
        if strip_flag:
            try:
                data = strip_name_section(data)
            except ValueError as err:
                sys.stderr.write(f"error: {err}\n")
                return 1
        br_val = brotli_size(data)
        if br_val is None:
            sys.stderr.write("error: brotli compression requires node, bun, python brotli package, or brotli CLI\n")
            return 1
        print(br_val)
        return 0
    if argv and argv[0] == "--transfer-size":
        strip_flag = False
        metric_arg: str | None = None
        file_arg = None
        idx = 1
        while idx < len(argv):
            tok = argv[idx]
            if tok == "--strip":
                strip_flag = True
                idx += 1
            elif tok == "--metric":
                if idx + 1 >= len(argv):
                    sys.stderr.write("error: --metric requires brotli or gzip\n")
                    return 2
                metric_arg = argv[idx + 1]
                idx += 2
            elif tok.startswith("--metric="):
                metric_arg = tok.split("=", 1)[1]
                idx += 1
            elif tok.startswith("--"):
                sys.stderr.write(f"unknown option: {tok}\n")
                return 2
            elif file_arg is None:
                file_arg = tok
                idx += 1
            else:
                sys.stderr.write(f"unknown option: {tok}\n")
                return 2
        if metric_arg is not None and metric_arg not in ("brotli", "gzip"):
            sys.stderr.write(f"invalid --metric: {metric_arg} (expected brotli or gzip)\n")
            return 2
        if not file_arg:
            sys.stderr.write("usage: wasm-size-report.py --transfer-size [--strip] [--metric brotli|gzip] FILE\n")
            return 2
        data = pathlib.Path(file_arg).read_bytes()
        if strip_flag:
            try:
                data = strip_name_section(data)
            except ValueError as err:
                sys.stderr.write(f"error: {err}\n")
                return 1
        measured = transfer_size(data, metric_arg)
        if measured is None:
            sys.stderr.write("error: brotli compression requires node, bun, python brotli package, or brotli CLI\n")
            return 1
        chosen_metric, comp_val, raw_val = measured
        print(f"{chosen_metric} {comp_val} {raw_val}")
        return 0
    if argv and argv[0] == "--raw-size":
        strip_flag = False
        file_arg = None
        for tok in argv[1:]:
            if tok == "--strip":
                strip_flag = True
            elif tok.startswith("--"):
                sys.stderr.write(f"unknown option: {tok}\n")
                return 2
            elif file_arg is None:
                file_arg = tok
            else:
                sys.stderr.write(f"unknown option: {tok}\n")
                return 2
        if not file_arg:
            sys.stderr.write("usage: wasm-size-report.py --raw-size [--strip] FILE\n")
            return 2
        data = pathlib.Path(file_arg).read_bytes()
        if strip_flag:
            try:
                data = strip_name_section(data)
            except ValueError as err:
                sys.stderr.write(f"error: {err}\n")
                return 1
        print(len(data))
        return 0
    wasm_path = named_path = manifest_path = None
    webgl_wasm_path = webgl_named_path = webgl_manifest_path = None
    auto_manifest = True
    as_json = False
    use_twiggy = True
    max_fn_bytes: int | None = None
    i = 0
    while i < len(argv):
        if argv[i] == "--wasm" and i + 1 < len(argv):
            wasm_path = argv[i + 1]; i += 2
        elif argv[i] == "--named" and i + 1 < len(argv):
            named_path = argv[i + 1]; i += 2
        elif argv[i] in ("--manifest", "--split-manifest") and i + 1 < len(argv):
            manifest_path = argv[i + 1]; i += 2
        elif argv[i] == "--webgl-wasm" and i + 1 < len(argv):
            webgl_wasm_path = argv[i + 1]; i += 2
        elif argv[i] == "--webgl-named" and i + 1 < len(argv):
            webgl_named_path = argv[i + 1]; i += 2
        elif argv[i] == "--webgl-manifest" and i + 1 < len(argv):
            webgl_manifest_path = argv[i + 1]; i += 2
        elif argv[i] == "--no-manifest":
            auto_manifest = False; i += 1
        elif argv[i] == "--json":
            as_json = True; i += 1
        elif argv[i] == "--no-twiggy":
            use_twiggy = False; i += 1
        elif argv[i] == "--max-fn-bytes" and i + 1 < len(argv):
            try:
                max_fn_bytes = int(argv[i + 1])
            except ValueError:
                sys.stderr.write(f"invalid --max-fn-bytes value: {argv[i + 1]}\n")
                return 2
            if max_fn_bytes <= 0:
                sys.stderr.write(f"--max-fn-bytes must be > 0, got {max_fn_bytes}\n")
                return 2
            i += 2
        else:
            sys.stderr.write(f"unknown option: {argv[i]}\n")
            return 2
    if not wasm_path:
        sys.stderr.write("usage: wasm-size-report.py --wasm FILE [--named FILE] [--manifest FILE] [--webgl-wasm FILE] [--webgl-manifest FILE] [--max-fn-bytes N] [--json] [--no-twiggy]\n")
        return 2

    def build_variant_report(v_wasm: str, v_named: str | None, v_manifest: str | None, default_manifest_name: str):
        sb = pathlib.Path(v_wasm).read_bytes()
        eff_named = v_named or v_wasm
        nb = sb if eff_named == v_wasm else pathlib.Path(eff_named).read_bytes()
        shipped = parse_wasm(sb)
        named = shipped if nb is sb else parse_wasm(nb)
        gz = len(gzip.compress(sb, mtime=0))
        br = brotli_size(sb)

        sec_agg: dict[str, list] = {}
        for sid, sname, sbytes in shipped["sections"]:
            entry = sec_agg.setdefault(sname, [sid, 0])
            entry[1] += sbytes
        sections = [
            {"id": v[0], "name": k, "bytes": v[1], "share": v[1] / len(sb) if sb else 0}
            for k, v in sorted(sec_agg.items(), key=lambda kv: -kv[1][1])
        ]

        cmap: dict[str, list[int]] = {}
        funcs, fcode = [], 0
        panic_b = panic_f = fmt_b = fmt_f = dbg_b = dbg_f = 0
        for local_i, sz in named["bodies"]:
            idx = named["imported"] + local_i
            raw = named["func_names"].get(idx)
            nm = demangle(raw) if raw else f"<unnamed#{idx}>"
            cr = crate_of(raw) if raw else "<unnamed>"
            fcode += sz
            if raw is not None:
                bucket = classify_panic_fmt_symbol(nm)
                if bucket == "panic":
                    panic_b += sz
                    panic_f += 1
                elif bucket == "debug_fmt":
                    dbg_b += sz
                    dbg_f += 1
                    fmt_b += sz
                    fmt_f += 1
                elif bucket == "fmt":
                    fmt_b += sz
                    fmt_f += 1
            funcs.append((idx, nm, cr, sz))
            c = cmap.setdefault(cr, [0, 0])
            c[0] += sz
            c[1] += 1
        all_crates_rows = [
            {"crate": k, "bytes": b, "share": b / fcode if fcode else 0, "functions": f}
            for k, b, f in sorted(((k, v[0], v[1]) for k, v in cmap.items()), key=lambda x: (-x[1], x[0]))
        ]
        panic_fmt = {
            "panic": {"bytes": panic_b, "functions": panic_f, "share": panic_b / fcode if fcode else 0},
            "fmt": {"bytes": fmt_b, "functions": fmt_f, "share": fmt_b / fcode if fcode else 0},
            "debug_fmt": {"bytes": dbg_b, "functions": dbg_f, "share": dbg_b / fcode if fcode else 0},
            "total": {
                "bytes": panic_b + fmt_b,
                "functions": panic_f + fmt_f,
                "share": (panic_b + fmt_b) / fcode if fcode else 0,
            },
        }
        source_paths = scan_source_paths([sb[ps:pe] for ps, pe in shipped["data_ranges"]], shipped["data_bytes"])
        sorted_funcs = sorted(funcs, key=lambda x: (-x[3], x[0]))
        topf = sorted_funcs[:15]
        named_indices_match = (
            len(named["bodies"]) == len(shipped["bodies"])
            and named["imported"] == shipped["imported"]
        )
        if max_fn_bytes is not None and named is not shipped and not named_indices_match:
            raise ValueError(
                f"--named function table mismatch for {v_wasm}: "
                f"shipped has {len(shipped['bodies'])} defined + {shipped['imported']} imported, "
                f"--named has {len(named['bodies'])} defined + {named['imported']} imported"
            )
        shipped_funcs = []
        for local_i, sz in shipped["bodies"]:
            idx = shipped["imported"] + local_i
            raw = shipped["func_names"].get(idx)
            if raw is None and named_indices_match:
                raw = named["func_names"].get(idx)
            nm = demangle(raw) if raw else f"<unnamed#{idx}>"
            cr = crate_of(raw) if raw else "<unnamed>"
            shipped_funcs.append((idx, nm, cr, sz))
        shipped_sorted = sorted(shipped_funcs, key=lambda x: (-x[3], x[0]))
        max_fn = shipped_sorted[0][3] if shipped_sorted else 0
        text_full_crates = [dict(row) for row in all_crates_rows if row["crate"] in TEXT_FULL_CRATES]
        text_full_bytes = sum(c["bytes"] for c in text_full_crates)
        text_full_funcs = sum(c["functions"] for c in text_full_crates)
        text_full = (
            {
                "bytes": text_full_bytes,
                "share": text_full_bytes / fcode if fcode else 0,
                "functions": text_full_funcs,
                "crates": text_full_crates,
            }
            if named["has_name"]
            else None
        )
        rep = {
            "file": v_wasm,
            "sizes": {"raw": len(sb), "gzip": gz, "brotli": br},
            "data_bytes": shipped["data_bytes"],
            "code_bytes": shipped["code_bytes"],
            "function_code_bytes": fcode,
            "function_count": len(named["bodies"]),
            "max_function_bytes": max_fn,
            "imported_function_count": named["imported"],
            "has_name_section": named["has_name"],
            "panic_fmt": panic_fmt,
            "source_paths": source_paths,
            "sections": sections,
            "crates": all_crates_rows[:20],
            "all_crates": all_crates_rows,
            "text_full": text_full,
            "top_functions": [{"index": idx, "name": nm, "crate": cr, "bytes": b, "share": b / fcode if fcode else 0} for idx, nm, cr, b in topf],
        }
        if max_fn_bytes is not None:
            oversized = [
                {"index": idx, "name": nm, "crate": cr, "bytes": b}
                for idx, nm, cr, b in shipped_sorted
                if b > max_fn_bytes
            ]
            rep["max_fn_bytes_limit"] = max_fn_bytes
            rep["oversized_functions"] = oversized
        eff_man = v_manifest
        if not eff_man and auto_manifest:
            sibling = pathlib.Path(v_wasm).parent / default_manifest_name
            if sibling.is_file():
                eff_man = str(sibling)
        if eff_man:
            rep["split"] = analyze_split_manifest(eff_man, rep)
        return rep, eff_named

    def print_text_report(rep: dict, eff_named_path: str | None, allow_twiggy: bool):
        raw_len = rep["sizes"]["raw"]
        gz_val = rep["sizes"]["gzip"]
        br_val = rep["sizes"]["brotli"]
        br_s = f"{br_val:,} bytes brotli" if br_val is not None else "brotli n/a"
        print(f"=== Wasm Size Report: {rep['file']} ===")
        print(f"Total:  {raw_len:,} bytes raw | {gz_val:,} bytes gzip | {br_s}")
        print(f"Data:   {rep['data_bytes']:,} bytes ({(rep['data_bytes'] / raw_len * 100 if raw_len else 0):.1f}% of raw)")
        print(f"Code:   {rep['code_bytes']:,} bytes ({(rep['code_bytes'] / raw_len * 100 if raw_len else 0):.1f}% of raw, {rep['function_count']:,} functions)")
        if rep.get("panic_fmt") and rep.get("has_name_section"):
            pf = rep["panic_fmt"]
            print(
                f"Panic/fmt: {pf['total']['bytes']:,} bytes ({pf['total']['share'] * 100:.1f}% of fn code, shallow; "
                f"panic {pf['panic']['bytes']:,} B, fmt {pf['fmt']['bytes']:,} B incl. Debug {pf['debug_fmt']['bytes']:,} B)"
            )
        if rep.get("source_paths"):
            sp = rep["source_paths"]
            print(
                f"Paths:  {sp['bytes']:,} bytes in {sp['count']:,} .rs paths "
                f"({sp['share'] * 100:.1f}% of data; {sp['rune_count']:,} Rune, {sp['rune_bytes']:,} B)"
            )
        if "split" in rep:
            sp = rep["split"]
            build_tag = f" (build {sp['build_id']})" if sp.get("build_id") else ""
            rows = [sp["main"]] + ([sp["shared"]] if sp.get("shared") is not None else []) + sp["chunks"]
            nw = max(18, *(len(r["name"]) for r in rows))
            fw = max(24, *(len(r["file"]) for r in rows))
            print(f"\nSplit chunks{build_tag}:\n  {'Chunk':<{nw}} {'File':<{fw}} {'Raw':>12} {'Brotli':>12}")
            for r in rows:
                r_br = f"{r['sizes']['brotli']:,}" if r["sizes"]["brotli"] is not None else "n/a"
                print(f"  {r['name']:<{nw}} {r['file']:<{fw}} {r['sizes']['raw']:>12,} {r_br:>12}")
            t_lbl = f"total ({sp['totals']['module_count']} modules)"
            t_br = f"{sp['totals']['brotli']:,}" if sp["totals"]["brotli"] is not None else "n/a"
            print(f"  {t_lbl:<{nw}} {'':<{fw}} {sp['totals']['raw']:>12,} {t_br:>12}")
        if rep["sections"]:
            print(f"\nSections:\n  {'Section':<22} {'Bytes':>12} {'Share':>7}")
            for s in rep["sections"]:
                print(f"  {s['name']:<22} {s['bytes']:>12,} {s['share'] * 100:>6.1f}%")
        if rep["crates"]:
            print(f"\nTop crates (by code bytes):\n  {'Crate':<28} {'Bytes':>12} {'Share':>7} {'Funcs':>7}")
            for c in rep["crates"]:
                print(f"  {c['crate']:<28} {c['bytes']:>12,} {c['share'] * 100:>6.1f}% {c['functions']:>7,}")
            if rep.get("has_name_section") and rep.get("text_full") is not None:
                tf = rep["text_full"]
                detail = (
                    "; " + ", ".join(f"{c['crate']} {c['bytes']:,}" for c in tf["crates"])
                    if tf["crates"]
                    else ""
                )
                print(
                    f"  text-full subtotal: {tf['bytes']:,} bytes "
                    f"({tf['share'] * 100:.1f}% of code, {tf['functions']:,} functions{detail})"
                )
        twiggy_printed = False
        if allow_twiggy and eff_named_path and shutil.which("twiggy"):
            for cmd, label in (("top", "Twiggy top (shallow size):"), ("dominators", "Twiggy dominators (retained size):")):
                r = subprocess.run(["twiggy", cmd, "-n", "15", eff_named_path], capture_output=True, text=True)
                if r.returncode == 0 and r.stdout.strip():
                    print(f"\n{label}\n{r.stdout.rstrip()}")
                    twiggy_printed = True
        if not twiggy_printed and rep["top_functions"]:
            print(f"\nTop functions (by code bytes):\n  {'Bytes':>10} {'Share':>7}  Function")
            for f in rep["top_functions"]:
                print(f"  {f['bytes']:>10,} {f['share'] * 100:>6.1f}%  {f['name']}")

    try:
        report, eff_named = build_variant_report(wasm_path, named_path, manifest_path, "split-manifest.json")
        if webgl_wasm_path:
            gl_report, _ = build_variant_report(
                webgl_wasm_path, webgl_named_path, webgl_manifest_path, "split-manifest-webgl.json"
            )
            report["webgl"] = gl_report
    except (OSError, ValueError, json.JSONDecodeError) as err:
        sys.stderr.write(f"error: {err}\n")
        return 1

    violations: list[tuple[str, dict]] = []
    if max_fn_bytes is not None:
        for fn in report.get("oversized_functions", []):
            violations.append((report["file"], fn))
        if "webgl" in report:
            for fn in report["webgl"].get("oversized_functions", []):
                violations.append((report["webgl"]["file"], fn))

    if as_json:
        print(json.dumps(report, indent=2))
    else:
        print_text_report(report, eff_named, use_twiggy)
        if "webgl" in report:
            print()
            print_text_report(report["webgl"], None, False)

    if violations:
        sys.stderr.write(
            f"error: {len(violations)} function(s) exceed --max-fn-bytes={max_fn_bytes}:\n"
        )
        for vfile, fn in violations[:10]:
            sys.stderr.write(f"  {fn['bytes']:,} B  {fn['name']} ({vfile})\n")
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))