#!/usr/bin/env python3
"""Regenerates src/icons.rs: @opencode/ui's artwork and compatibility names in catalog order.

usage: tools/icons.py <opencode>/packages/ui/src/icons > src/icons.rs
"""
import re
import struct
import sys
from decimal import Decimal
from fractions import Fraction
from pathlib import Path

# Card title icons draw at stroke-width 1.5 (card.css); these get a `_BOLD` twin.
BOLD = ["circle-ban-sign", "warning", "circle-check", "help", "dash"]

_ARITY = {
    "M": 2, "m": 2, "L": 2, "l": 2, "H": 1, "h": 1, "V": 1, "v": 1,
    "C": 6, "c": 6, "S": 4, "s": 4, "Q": 4, "q": 4, "T": 2, "t": 2,
    "A": 7, "a": 7, "Z": 0, "z": 0,
}
_PATH_TAG_RE = re.compile(r"<path\b[^>]*>")
_D_ATTR_RE = re.compile(r'\bd="([^"]*)"')
_OPACITY_ZERO_RE = re.compile(r'\b(opacity|fill-opacity|stroke-opacity|stroke-width)="0\.(\d+)"')
_F32_ZERO = struct.unpack("<f", struct.pack("<f", 0.0))[0]
_F32_ONE = struct.unpack("<f", struct.pack("<f", 1.0))[0]
_F32_TWO = struct.unpack("<f", struct.pack("<f", 2.0))[0]
_F32_TEN = struct.unpack("<f", struct.pack("<f", 10.0))[0]
_F32_TENTH = struct.unpack("<f", struct.pack("<f", 0.1))[0]


def _f32(x):
    return struct.unpack("<f", struct.pack("<f", float(x)))[0]


def _f32_bits(x):
    return struct.unpack("<I", struct.pack("<f", float(x)))[0]


def _exact_f32(tok):
    """Exact decimal-to-IEEE-754 binary32 (round-to-nearest-even) without double rounding."""
    neg = tok.startswith("-")
    val = Fraction(tok)
    if val == 0:
        return struct.unpack("<f", struct.pack("<I", 0x80000000 if neg else 0))[0]
    val = -val if neg else val
    num, den = val.numerator, val.denominator
    # Shift so 2^23 <= num/den < 2^24 (or subnormal exponent -149).
    exp = num.bit_length() - den.bit_length()
    if exp >= 0:
        if num < (den << exp):
            exp -= 1
    else:
        if (num << -exp) < den:
            exp -= 1
    if exp > 127:
        return struct.unpack("<f", struct.pack("<I", 0xFF800000 if neg else 0x7F800000))[0]
    if exp < -150:
        bits = 0
    else:
        shift = exp - 23 if exp >= -126 else -149
        if shift >= 0:
            sden = den << shift
            q, r = divmod(num, sden)
        else:
            sden = den
            q, r = divmod(num << -shift, sden)
        twice_r = r << 1
        if twice_r > sden or (twice_r == sden and (q & 1)):
            q += 1
        if exp < -126:
            bits = q  # carries cleanly into exp=1 when q == 1 << 23
        else:
            if q == (1 << 24):
                q >>= 1
                exp += 1
            bits = 0x7F800000 if exp > 127 else ((exp + 127) << 23) | (q & 0x7FFFFF)
    if neg:
        bits |= 0x80000000
    return struct.unpack("<f", struct.pack("<I", bits))[0]


def _blink_number(tok):
    """Matches `crates/rune-shape/src/svg_path.rs::blink_number` for finite non-exponent inputs."""
    sign = _f32(-1.0) if tok.startswith("-") else _F32_ONE
    s = tok[1:] if tok[:1] in "+-" else tok
    if "e" in s or "E" in s:
        return _exact_f32(tok)
    int_d, frac_d = s.split(".", 1) if "." in s else (s, "")
    int_d = int_d.lstrip("0")
    had_nz = bool(int_d) or any(c != "0" for c in frac_d)
    integer = _F32_ZERO
    mul = _F32_ONE
    for c in reversed(int_d):
        if c != "0":
            integer = _f32(integer + _f32(mul * _f32(ord(c) - 48)))
        mul = _f32(mul * _F32_TEN)
    dec = _F32_ZERO
    frac = _F32_ONE
    for c in frac_d:
        frac = _f32(frac * _F32_TENTH)
        dec = _f32(dec + _f32(_f32(ord(c) - 48) * frac))
    num = _f32(_f32(integer + dec) * sign)
    bits = _f32_bits(num)
    if (bits & 0x7F800000) in (0, 0x7F800000) and had_nz:
        return _exact_f32(tok)
    return num


def _parse_tokens(d):
    out = []
    i, n = 0, len(d)
    cmd = ""

    def skip_ws():
        nonlocal i
        while i < n and d[i] in " \t\n\r\x0c":
            i += 1

    def skip_cws():
        nonlocal i
        skip_ws()
        if i < n and d[i] == ",":
            i += 1
            skip_ws()

    def read_num():
        nonlocal i
        start = i
        if i < n and d[i] in "+-":
            i += 1
        digits = 0
        while i < n and "0" <= d[i] <= "9":
            i += 1
            digits += 1
        if i < n and d[i] == ".":
            i += 1
            while i < n and "0" <= d[i] <= "9":
                i += 1
                digits += 1
        if digits == 0:
            raise ValueError(f"expected number at offset {i}")
        if i < n and d[i] in "eE":
            mark = i
            i += 1
            if i < n and d[i] in "+-":
                i += 1
            ed = 0
            while i < n and "0" <= d[i] <= "9":
                i += 1
                ed += 1
            if ed == 0:
                i = mark
        tok = d[start:i]
        skip_cws()
        return tok

    def read_flag():
        nonlocal i
        if i >= n or d[i] not in "01":
            raise ValueError(f"expected arc flag at offset {i}")
        tok = d[i]
        i += 1
        skip_cws()
        return tok

    skip_ws()
    while i < n:
        c = d[i]
        if c.isalpha():
            if not out and c not in "Mm":
                raise ValueError(f"path must start with M/m, got {c!r}")
            cmd = c
            i += 1
            skip_ws()
        elif cmd in ("", "Z", "z"):
            raise ValueError(f"unexpected {c!r} at offset {i}")
        if cmd not in _ARITY:
            raise ValueError(f"unknown path command {cmd!r}")
        if cmd in "Aa":
            args = [read_num(), read_num(), read_num(), read_flag(), read_flag(), read_num(), read_num()]
        else:
            args = [read_num() for _ in range(_ARITY[cmd])]
        out.append((cmd, args))
        if cmd == "M":
            cmd = "L"
        elif cmd == "m":
            cmd = "l"
        skip_cws()
    return out


def _norm_num(tok):
    if "e" in tok or "E" in tok:
        return tok
    neg = tok.startswith("-")
    s = tok[1:] if tok[:1] in "+-" else tok
    if "." in s:
        ip, fp = s.split(".", 1)
        ip, fp = ip.lstrip("0"), fp.rstrip("0")
        if not ip and not fp:
            return "-0" if neg else "0"
        res = f"{ip}.{fp}" if fp else ip
    else:
        res = s.lstrip("0")
        if not res:
            return "-0" if neg else "0"
    return f"-{res}" if neg else res


def _safe_norm(tok):
    nt = _norm_num(tok)
    if _f32_bits(_blink_number(nt)) == _f32_bits(_blink_number(tok)) and _f32_bits(_exact_f32(nt)) == _f32_bits(_exact_f32(tok)):
        return nt
    return tok


def _fmt_dec(dv):
    return "0" if dv == 0 else _norm_num(format(dv.normalize(), "f"))


def _exact_abs_list(abs_b, abs_s, abs_d):
    out = []
    for b, s, dv in zip(abs_b, abs_s, abs_d):
        tok = _fmt_dec(dv)
        if _f32_bits(_blink_number(tok)) == _f32_bits(b) and _f32_bits(_exact_f32(tok)) == _f32_bits(s):
            out.append(tok)
        else:
            return None
    return out


def _exact_delta_str(orig_b, orig_s, cur_b, cur_s, dec_diff):
    cands = [_fmt_dec(dec_diff)]
    df = float(dec_diff)
    for places in range(7):
        tok = _norm_num(f"{round(df, places):.{places}f}")
        if tok not in cands:
            cands.append(tok)
    cands.sort(key=len)
    ob, os_ = _f32_bits(orig_b), _f32_bits(orig_s)
    for tok in cands:
        if "e" in tok or "E" in tok:
            continue
        if _f32_bits(_f32(cur_b + _blink_number(tok))) == ob and _f32_bits(_f32(cur_s + _exact_f32(tok))) == os_:
            return tok
    return None


def compact_path_d(d):
    """Bit-exact SVG 2 path compaction preserving every emitted `f32` vertex in both
    `rune_shape::parse_svg_path` (`blink_number`) and `rune_svg::parse_path_d` (`str::parse`)."""
    items = _parse_tokens(d)
    bcx = bcy = bsx = bsy = _F32_ZERO
    scx = scy = ssx = ssy = _F32_ZERO
    dcx = dcy = dsx = dsy = Decimal(0)
    blt = blc = slt = slc = None
    prev_cmd = ""
    prev_dot = False
    prev_flag = False
    buf = []

    def render(cmd, args):
        parts = []
        pd, pf = prev_dot, prev_flag
        if not (cmd == prev_cmd and cmd not in ("M", "m", "Z", "z")):
            parts.append(cmd)
            pd = pf = False
        is_arc = cmd in "Aa"
        for j, tok in enumerate(args):
            is_flag = is_arc and j in (3, 4)
            if not (
                (parts and parts[-1][-1].isalpha())
                or pf
                or tok.startswith("-")
                or (tok.startswith(".") and pd)
            ):
                parts.append(" ")
            parts.append(tok)
            pd = "." in tok
            pf = is_flag
        return "".join(parts), pd, pf

    def emit_best(cands, orig_cmd):
        nonlocal prev_cmd, prev_dot, prev_flag
        # Require >= 2 bytes saved before flipping an uppercase source command to lowercase so
        # 1-byte wins do not fragment command-case entropy for Brotli.
        scored = []
        for cmd, args in cands:
            text, pd, pf = render(cmd, args)
            pen = 1 if (cmd.islower() and not orig_cmd.islower()) else 0
            tie = 0 if cmd == orig_cmd else (1 if cmd.isupper() else 2)
            scored.append((len(text) + pen, tie, text, pd, pf, cmd))
        _, _, text, prev_dot, prev_flag, chosen = min(scored)
        buf.append(text)
        prev_cmd = "L" if chosen == "M" else ("l" if chosen == "m" else chosen)

    def exact_rel_list(abs_b, abs_s, abs_d):
        out = []
        for idx, (b, s, dv) in enumerate(zip(abs_b, abs_s, abs_d)):
            cb, cs, cd = (bcx, scx, dcx) if idx % 2 == 0 else (bcy, scy, dcy)
            tok = _exact_delta_str(b, s, cb, cs, dv - cd)
            if tok is None:
                return None
            out.append(tok)
        return out

    for idx, (cmd, args) in enumerate(items):
        rel, up = cmd.islower(), cmd.upper()
        if up == "Z":
            emit_best([(cmd, [])], cmd)
            bcx, bcy, scx, scy, dcx, dcy = bsx, bsy, ssx, ssy, dsx, dsy
            blt = blc = slt = slc = None
            continue
        box, boy = (bcx, bcy) if rel else (_F32_ZERO, _F32_ZERO)
        sox, soy = (scx, scy) if rel else (_F32_ZERO, _F32_ZERO)
        dox, doy = (dcx, dcy) if rel else (Decimal(0), Decimal(0))
        if up in ("M", "L", "T"):
            nb = [_f32(_blink_number(args[0]) + box), _f32(_blink_number(args[1]) + boy)]
            ns = [_f32(_exact_f32(args[0]) + sox), _f32(_exact_f32(args[1]) + soy)]
            nd = [Decimal(args[0]) + dox, Decimal(args[1]) + doy]
            cands = [(cmd, [_safe_norm(args[0]), _safe_norm(args[1])])]
            ea = _exact_abs_list(nb, ns, nd)
            er = exact_rel_list(nb, ns, nd)
            if ea:
                cands.append((up, ea))
            if er and not (up == "M" and idx == 0):
                cands.append((up.lower(), er))
            if up == "L":
                if _f32_bits(nb[1]) == _f32_bits(bcy) and _f32_bits(ns[1]) == _f32_bits(scy):
                    if ea:
                        cands.append(("H", [ea[0]]))
                    if er:
                        cands.append(("h", [er[0]]))
                    elif rel:
                        cands.append(("h", [_safe_norm(args[0])]))
                if _f32_bits(nb[0]) == _f32_bits(bcx) and _f32_bits(ns[0]) == _f32_bits(scx):
                    if ea:
                        cands.append(("V", [ea[1]]))
                    if er:
                        cands.append(("v", [er[1]]))
                    elif rel:
                        cands.append(("v", [_safe_norm(args[1])]))
            emit_best(cands, cmd)
            if up == "T":
                blc = (_f32(_f32(_F32_TWO * bcx) - blc[0]), _f32(_f32(_F32_TWO * bcy) - blc[1])) if blt == "Q" else (bcx, bcy)
                slc = (_f32(_f32(_F32_TWO * scx) - slc[0]), _f32(_f32(_F32_TWO * scy) - slc[1])) if slt == "Q" else (scx, scy)
                blt = slt = "Q"
            else:
                blt = blc = slt = slc = None
            bcx, bcy, scx, scy, dcx, dcy = nb[0], nb[1], ns[0], ns[1], nd[0], nd[1]
            if up == "M":
                bsx, bsy, ssx, ssy, dsx, dsy = bcx, bcy, scx, scy, dcx, dcy
        elif up in ("H", "V"):
            is_h = up == "H"
            nb = _f32(_blink_number(args[0]) + (box if is_h else boy))
            ns = _f32(_exact_f32(args[0]) + (sox if is_h else soy))
            nd = Decimal(args[0]) + (dox if is_h else doy)
            cands = [(cmd, [_safe_norm(args[0])])]
            ea = _exact_abs_list([nb], [ns], [nd])
            if ea:
                cands.append((up, ea))
            cb, cs, cd = (bcx, scx, dcx) if is_h else (bcy, scy, dcy)
            sr = _exact_delta_str(nb, ns, cb, cs, nd - cd)
            if sr is not None:
                cands.append((up.lower(), [sr]))
            emit_best(cands, cmd)
            if is_h:
                bcx, scx, dcx = nb, ns, nd
            else:
                bcy, scy, dcy = nb, ns, nd
            blt = blc = slt = slc = None
        elif up in ("C", "S", "Q"):
            k = len(args)
            nb = [_f32(_blink_number(args[j]) + (box if j % 2 == 0 else boy)) for j in range(k)]
            ns = [_f32(_exact_f32(args[j]) + (sox if j % 2 == 0 else soy)) for j in range(k)]
            nd = [Decimal(args[j]) + (dox if j % 2 == 0 else doy) for j in range(k)]
            cands = [(cmd, [_safe_norm(a) for a in args])]
            ea = _exact_abs_list(nb, ns, nd)
            er = exact_rel_list(nb, ns, nd)
            if ea:
                cands.append((up, ea))
            if er:
                cands.append((up.lower(), er))
            if up == "C":
                brx, bry = (_f32(_f32(_F32_TWO * bcx) - blc[0]), _f32(_f32(_F32_TWO * bcy) - blc[1])) if blt == "C" else (bcx, bcy)
                srx, sry = (_f32(_f32(_F32_TWO * scx) - slc[0]), _f32(_f32(_F32_TWO * scy) - slc[1])) if slt == "C" else (scx, scy)
                if (_f32_bits(nb[0]), _f32_bits(nb[1]), _f32_bits(ns[0]), _f32_bits(ns[1])) == (
                    _f32_bits(brx), _f32_bits(bry), _f32_bits(srx), _f32_bits(sry)
                ):
                    if ea:
                        cands.append(("S", ea[2:]))
                    if er:
                        cands.append(("s", er[2:]))
            emit_best(cands, cmd)
            curve = "Q" if up == "Q" else "C"
            blt, blc = curve, (nb[k - 4], nb[k - 3])
            slt, slc = curve, (ns[k - 4], ns[k - 3])
            bcx, bcy, scx, scy, dcx, dcy = nb[k - 2], nb[k - 1], ns[k - 2], ns[k - 1], nd[k - 2], nd[k - 1]
        elif up == "A":
            nb = [_f32(_blink_number(args[5]) + box), _f32(_blink_number(args[6]) + boy)]
            ns = [_f32(_exact_f32(args[5]) + sox), _f32(_exact_f32(args[6]) + soy)]
            nd = [Decimal(args[5]) + dox, Decimal(args[6]) + doy]
            pre = [_safe_norm(args[0]), _safe_norm(args[1]), _safe_norm(args[2]), args[3], args[4]]
            cands = [(cmd, pre + [_safe_norm(args[5]), _safe_norm(args[6])])]
            ea = _exact_abs_list(nb, ns, nd)
            er = exact_rel_list(nb, ns, nd)
            if ea:
                cands.append(("A", pre + ea))
            if er:
                cands.append(("a", pre + er))
            emit_best(cands, cmd)
            bcx, bcy, scx, scy, dcx, dcy = nb[0], nb[1], ns[0], ns[1], nd[0], nd[1]
            blt = blc = slt = slc = None
    return "".join(buf)


def compact_svg_body(body):
    body = re.sub(r">\s+<", "><", body.strip())
    body = re.sub(r"\s+/>", "/>", body)
    body = _OPACITY_ZERO_RE.sub(lambda m: f'{m.group(1)}=".{m.group(2)}"', body)
    return _PATH_TAG_RE.sub(
        lambda m: _D_ATTR_RE.sub(lambda dm: f'd="{compact_path_d(dm.group(1))}"', m.group(0), count=1),
        body,
    )


def main():
    root = Path(sys.argv[1])
    catalog = (root / "catalog.ts").read_text()

    icons = {}
    for m in re.finditer(r'\n  "?([a-z0-9-]+)"?: \{\s*viewBox: "0 0 (\d+) \d+",\s*body: `([^`]*)`', catalog):
        icons[m.group(1)] = (int(m.group(2)), compact_svg_body(m.group(3)))
    alias_block = catalog.split("const aliases = {", 1)[1].split("}", 1)[0]
    aliases = dict(re.findall(r'\n  "?([a-z0-9-]+)"?: "([a-z0-9-]+)",', alias_block))

    print("//! Generated by tools/icons.py from @opencode/ui's icon catalog. Do not edit.")
    print("#![allow(dead_code)]")
    print("use rune::Icon;")
    for name in [*icons, *aliases]:
        target = aliases.get(name, name)
        view, body = icons[target]
        ident = name.upper().replace("-", "_")
        value = f'..{target.upper().replace("-", "_")}' if name in aliases else f'view: {view}.0, body: r#"{body}"#'
        print(f'pub static {ident}: Icon = Icon {{ name: "{name}", {value} }};')
        if name in BOLD:
            bold = body.replace('stroke="currentColor"', 'stroke="currentColor" stroke-width="1.5"')
            print(f'pub static {ident}_BOLD: Icon = Icon {{ name: "{name}-bold", view: {view}.0, body: r#"{bold}"# }};')
    print()
    print("/// Every icon by its catalog name, for a gallery or a name read from data.")
    print("pub static ALL: &[&Icon] = &[")
    for name in [*icons, *aliases]:
        print(f'    &{name.upper().replace("-", "_")},')
    print("];")


if __name__ == "__main__":
    main()
