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
    sections, bodies, func_names = [], [], {}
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
        sec_name = f"custom:{cname}" if cname is not None else SECTION_NAMES.get(sid, f"section_{sid}")
        sections.append((sid, sec_name, pe - start))
        pos = pe
    return {
        "sections": sections, "imported": imported_funcs, "bodies": bodies,
        "func_names": func_names, "data_bytes": data_bytes, "code_bytes": code_bytes,
        "has_name": has_name,
    }


def demangle(sym: str) -> str:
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
            out = "::".join(x[1:] if x.startswith("_$") else x for x in parts)
            for k, v in (("$LT$", "<"), ("$GT$", ">"), ("$RF$", "&"), ("$BP$", "*"),
                         ("$C$", ","), ("$LP$", "("), ("$RP$", ")"), ("$u20$", " ")):
                out = out.replace(k, v)
            return out.replace("..", "::")
    if sym.startswith("_R"):
        m = re.search(r"C(?:s[0-9a-zA-Z]*_)?(?:u)?(\d+)_?([A-Za-z_][A-Za-z0-9_]*)", sym[2:])
        if m and len(m.group(2)) >= int(m.group(1)):
            return f"{m.group(2)[:int(m.group(1))]}::{sym}"
    return re.sub(r"::h[0-9a-f]{16}$", "", sym)


def crate_of(sym: str) -> str:
    d = demangle(sym)
    if d.startswith("<"):
        m = re.search(r"([A-Za-z_][A-Za-z0-9_]*)::", d)
        if m:
            return m.group(1)
    m = re.match(r"([A-Za-z_][A-Za-z0-9_]*)::", d)
    if m:
        return m.group(1)
    if d.startswith(("__wbindgen_", "__wbg_", "wasm_bindgen")):
        return "wasm_bindgen"
    if d.startswith("__") or d in ("memcpy", "memset", "memmove", "memcmp", "rust_eh_personality"):
        return "<runtime>"
    return "<extern>"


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
    wasm_path = named_path = None
    as_json = False
    use_twiggy = True
    i = 0
    while i < len(argv):
        if argv[i] == "--wasm" and i + 1 < len(argv):
            wasm_path = argv[i + 1]; i += 2
        elif argv[i] == "--named" and i + 1 < len(argv):
            named_path = argv[i + 1]; i += 2
        elif argv[i] == "--json":
            as_json = True; i += 1
        elif argv[i] == "--no-twiggy":
            use_twiggy = False; i += 1
        else:
            sys.stderr.write(f"unknown option: {argv[i]}\n")
            return 2
    if not wasm_path:
        sys.stderr.write("usage: wasm-size-report.py --wasm FILE [--named FILE] [--json] [--no-twiggy]\n")
        return 2

    sb = pathlib.Path(wasm_path).read_bytes()
    eff_named = named_path or wasm_path
    nb = sb if eff_named == wasm_path else pathlib.Path(eff_named).read_bytes()
    try:
        shipped = parse_wasm(sb)
        named = shipped if nb is sb else parse_wasm(nb)
    except ValueError as err:
        sys.stderr.write(f"error: {err}\n")
        return 1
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
    for local_i, sz in named["bodies"]:
        idx = named["imported"] + local_i
        raw = named["func_names"].get(idx)
        nm = demangle(raw) if raw else f"<unnamed#{idx}>"
        cr = crate_of(raw) if raw else "<unnamed>"
        fcode += sz
        funcs.append((idx, nm, cr, sz))
        c = cmap.setdefault(cr, [0, 0])
        c[0] += sz
        c[1] += 1
    crates = sorted(((k, v[0], v[1]) for k, v in cmap.items()), key=lambda x: (-x[1], x[0]))
    topf = sorted(funcs, key=lambda x: (-x[3], x[0]))[:15]
    report = {
        "file": wasm_path,
        "sizes": {"raw": len(sb), "gzip": gz, "brotli": br},
        "data_bytes": shipped["data_bytes"],
        "code_bytes": shipped["code_bytes"],
        "function_code_bytes": fcode,
        "function_count": len(named["bodies"]),
        "imported_function_count": named["imported"],
        "has_name_section": named["has_name"],
        "sections": sections,
        "crates": [{"crate": k, "bytes": b, "share": b / fcode if fcode else 0, "functions": f} for k, b, f in crates[:20]],
        "top_functions": [{"index": idx, "name": nm, "crate": cr, "bytes": b, "share": b / fcode if fcode else 0} for idx, nm, cr, b in topf],
    }
    if as_json:
        print(json.dumps(report, indent=2))
        return 0

    br_s = f"{br:,} bytes brotli" if br is not None else "brotli n/a"
    print(f"=== Wasm Size Report: {wasm_path} ===")
    print(f"Total:  {len(sb):,} bytes raw | {gz:,} bytes gzip | {br_s}")
    print(f"Data:   {shipped['data_bytes']:,} bytes ({(shipped['data_bytes'] / len(sb) * 100 if sb else 0):.1f}% of raw)")
    print(f"Code:   {shipped['code_bytes']:,} bytes ({(shipped['code_bytes'] / len(sb) * 100 if sb else 0):.1f}% of raw, {len(named['bodies']):,} functions)")
    if sections:
        print(f"\nSections:\n  {'Section':<22} {'Bytes':>12} {'Share':>7}")
        for s in sections:
            print(f"  {s['name']:<22} {s['bytes']:>12,} {s['share'] * 100:>6.1f}%")
    if report["crates"]:
        print(f"\nTop crates (by code bytes):\n  {'Crate':<28} {'Bytes':>12} {'Share':>7} {'Funcs':>7}")
        for c in report["crates"]:
            print(f"  {c['crate']:<28} {c['bytes']:>12,} {c['share'] * 100:>6.1f}% {c['functions']:>7,}")
    twiggy_printed = False
    if use_twiggy and shutil.which("twiggy"):
        for cmd, label in (("top", "Twiggy top (shallow size):"), ("dominators", "Twiggy dominators (retained size):")):
            r = subprocess.run(["twiggy", cmd, "-n", "15", eff_named], capture_output=True, text=True)
            if r.returncode == 0 and r.stdout.strip():
                print(f"\n{label}\n{r.stdout.rstrip()}")
                twiggy_printed = True
    if not twiggy_printed and report["top_functions"]:
        print(f"\nTop functions (by code bytes):\n  {'Bytes':>10} {'Share':>7}  Function")
        for f in report["top_functions"]:
            print(f"  {f['bytes']:>10,} {f['share'] * 100:>6.1f}%  {f['name']}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))