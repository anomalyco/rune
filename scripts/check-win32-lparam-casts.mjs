#!/usr/bin/env node
// Win32 lParam pointer convention: a lexical guard, run by .github/workflows/check.yml.
//
// The convention: a window procedure turns an OS-supplied `lParam` into a pointer only with
// `std::ptr::with_exposed_provenance{,_mut}::<T>(lparam as usize)`, and touches the buffer only
// through raw place reads and writes (`ptr.read()`, `(&raw mut (*ptr).field).write(..)`), as
// `platform/win32/nccalcsize.rs` and `platform/win32/minmaxinfo.rs` do. A Rust reference to an
// OS buffer that is still held when `DefSubclassProc` forwards the message claims exclusive
// access to memory the next procedure writes (#5538, #5580). The input method's `WM_IME_REQUEST`
// buffers (`RECONVERTSTRING`, `IMECHARPOSITION`) in `platform/ime/windows.rs` follow the same
// convention.
//
// What this script fails on, in the production `.rs` files of `crates/rune/src/platform/win32/`,
// `crates/rune/src/window/win32/` and `crates/rune/src/platform/ime/`:
//   1. A cast to `*mut T` or `*const T` whose operand is a value named `lparam`, `l_param` or
//      `lParam`, with any spacing, wrapping parentheses or integer hops between them:
//      `lparam as *mut RECT`, `(lparam)as*const u16`, `(lparam as usize) as *mut T`.
//   2. A reference taken straight through such a value: `&*lparam`, `&mut *(lparam ...)`.
// Comments and string literals are skipped. Scalar uses are never flagged: `lparam as u32`,
// `lparam as usize`, `lparam != 0`, `x as LPARAM`.
//
// What it does not prove: this is a coding-convention check, not a proof of alias safety or of
// the absence of regressions. A renamed local (`let l = lparam; l as *mut T`), a parameter with
// another name (`data: LPARAM` in an enumeration callback, `l: LPARAM`), arithmetic before the
// cast (`(lparam + 8) as *mut T`), a `transmute`, and a reference built later from an
// already-raw pointer (`&mut *ptr`) all pass it. Win32 code outside the three trees is not
// scanned; today no `lparam` pointer cast exists elsewhere in `crates/rune/src/` (a handle
// value such as `native_view/windows/wndproc.rs`'s `lparam as HWND` is never dereferenced and
// is not a pointer-cast pattern the rule matches).
//
// Test files: `tests.rs`, `*_tests.rs` and files under a `tests/` folder are not production
// code. Their matches print as notes and do not fail the check. Today that is one line:
// `platform/win32/placement_tests.rs` reads `WM_WINDOWPOSCHANGED`'s `WINDOWPOS` through a shared
// reference in a probe subclass, and the reference ends before the probe forwards the message.
// There is no allow-list: every production match fails.
//
// Every run first checks the rule against built-in samples (detections and permitted forms), so
// CI verifies the patterns as well as the tree. `--self-test` runs only the samples.
//
// Usage: node scripts/check-win32-lparam-casts.mjs [--self-test] [repo-root]

import { readdirSync, readFileSync, realpathSync, statSync } from 'node:fs';
import { dirname, join, relative, resolve, sep } from 'node:path';
import { fileURLToPath } from 'node:url';

const ROOTS = [
    'crates/rune-host/src/platform/win32',
    'crates/rune-host/src/window/win32',
    'crates/rune-host/src/platform/ime',
    'crates/rune-shell/src/popup',
    'crates/rune-window/src/win32',
];

const NAME = String.raw`\b(?:lparam|l_param|lParam)\b`;
// Closing parentheses and `as <type>` hops (`as usize`, `as isize`) between the name and the
// pointer cast.
const HOPS = String.raw`(?:\s*\)|\s*\bas\s+(?!\*)[A-Za-z_][\w:]*)*`;
const RULES = [
    {
        what: 'casts an lParam to a raw pointer',
        re: new RegExp(NAME + HOPS + String.raw`\s*\bas\s*\*\s*(?:mut|const)\b`, 'g'),
    },
    {
        what: 'takes a reference through an lParam',
        re: new RegExp(String.raw`&\s*(?:mut\b\s*)?\*\s*(?:\(\s*)*` + NAME, 'g'),
    },
];
const FIX =
    'use std::ptr::with_exposed_provenance{,_mut}::<T>(lparam as usize) and raw place reads and ' +
    'writes (see crates/rune-host/src/platform/win32/nccalcsize.rs)';

const IDENT = /[A-Za-z0-9_]/;

/** `src` with comments and string and char literal contents replaced by spaces; newlines kept. */
export function blankNonCode(src) {
    const mask = (s) => s.replace(/[^\n]/g, ' ');
    let out = '';
    let i = 0;
    const n = src.length;
    while (i < n) {
        const prevIdent = i > 0 && IDENT.test(src[i - 1]);
        if (src.startsWith('//', i)) {
            const end = src.indexOf('\n', i);
            const j = end < 0 ? n : end;
            out += mask(src.slice(i, j));
            i = j;
            continue;
        }
        if (src.startsWith('/*', i)) {
            let depth = 1;
            let j = i + 2;
            while (j < n && depth > 0) {
                if (src.startsWith('/*', j)) {
                    depth++;
                    j += 2;
                } else if (src.startsWith('*/', j)) {
                    depth--;
                    j += 2;
                } else {
                    j++;
                }
            }
            out += mask(src.slice(i, j));
            i = j;
            continue;
        }
        const raw = prevIdent ? null : /^(?:br|cr|r)(#*)"/.exec(src.slice(i, i + 260));
        if (raw) {
            const close = '"' + raw[1];
            const end = src.indexOf(close, i + raw[0].length);
            const j = end < 0 ? n : end + close.length;
            out += mask(src.slice(i, j));
            i = j;
            continue;
        }
        const str = prevIdent ? null : /^(?:b|c)?"/.exec(src.slice(i, i + 2));
        if (str) {
            let j = i + str[0].length;
            while (j < n && src[j] !== '"') j += src[j] === '\\' ? 2 : 1;
            j = Math.min(j + 1, n);
            out += mask(src.slice(i, j));
            i = j;
            continue;
        }
        if (src[i] === "'") {
            const ch = /^'(?:\\(?:x[0-9a-fA-F]{2}|u\{[0-9a-fA-F]{1,6}\}|.)|[^\\'\n])'/.exec(
                src.slice(i, i + 12),
            );
            if (ch) {
                out += mask(ch[0]);
                i += ch[0].length;
                continue;
            }
        }
        out += src[i];
        i++;
    }
    return out;
}

/** 1-based line numbers in `src` that break the convention, with the rule each one breaks. */
export function findViolations(src) {
    const code = blankNonCode(src);
    const found = new Map();
    for (const rule of RULES) {
        for (const m of code.matchAll(rule.re)) {
            const line = code.slice(0, m.index).split('\n').length;
            if (!found.has(line)) found.set(line, rule);
        }
    }
    return [...found.entries()].sort((a, b) => a[0] - b[0]).map(([line, rule]) => ({ line, rule }));
}

/** Whether `rel` (a `/`-separated path inside a scanned tree) is test-only code. */
export function isTestFile(rel) {
    const parts = rel.split('/');
    const name = parts[parts.length - 1];
    return name === 'tests.rs' || name.endsWith('_tests.rs') || parts.slice(0, -1).includes('tests');
}

function rustFiles(dir) {
    const out = [];
    for (const entry of readdirSync(dir, { withFileTypes: true })) {
        const path = join(dir, entry.name);
        if (entry.isDirectory()) out.push(...rustFiles(path));
        else if (entry.isFile() && entry.name.endsWith('.rs')) out.push(path);
    }
    return out.sort();
}

// [source, flagged lines]: representative detections, then forms the rule must permit.
const SAMPLES = [
    ['let rect = &mut *(lparam as *mut RECT);', [1]],
    ['let ptr = lparam as *const u16;', [1]],
    ['let ptr = (lparam) as *mut RECT;', [1]],
    ['let ptr = ( lparam )as*const u16;', [1]],
    ['let ptr = (lparam as usize) as *mut RECT;', [1]],
    ['let ptr = lparam as isize as *const WINDOWPOS;', [1]],
    ['let ptr = lParam as *mut MINMAXINFO;', [1]],
    ['let ptr = l_param as *const u8;', [1]],
    ['let ptr = lparam as *mut _;', [1]],
    ['let wp = unsafe { &*(lparam as *const WINDOWPOS) };', [1]],
    ['let wp = unsafe { &*lparam };', [1]],
    ['let wp = unsafe { & mut * ( lparam ) };', [1]],
    ['let ptr = lparam\n    as *mut RECT;', [1]],
    ['fn f() {\n    // ok\n    let p = lparam as *const u16;\n}', [3]],
    ["let c = '\"'; let p = lparam as *const u16;", [1]],
    ["fn f<'a>(x: &'a u8) { let p = lparam as *mut u8; }", [1]],
    ['return unsafe { reconvert_string(&text, feed, lparam as *mut RECONVERTSTRING) };', [1]],
    ['let rs = unsafe { &*(lparam as *const RECONVERTSTRING) };', [1]],
    ['query_char_position(\n    hwnd,\n    rect,\n    lparam as *mut IMECHARPOSITION,\n)', [4]],
    ['let ptr = std::ptr::with_exposed_provenance_mut::<RECT>(lparam as usize);', []],
    ['let ptr = std::ptr::with_exposed_provenance::<u16>(lparam as usize);', []],
    ['let rs = std::ptr::with_exposed_provenance::<RECONVERTSTRING>(lparam as usize);', []],
    ['let n = unsafe { (&raw const (*rs).dwCompStrLen).read() };', []],
    ['if super::windows_composition_has_preedit_update(lparam) {}', []],
    ['let child = lparam as HWND;', []],
    ['let w = (lparam as u32) & 0xffff;', []],
    ['let h = ((lparam as u32) >> 16) & 0xffff;', []],
    ['DefSubclassProc(hwnd, WM_GETMINMAXINFO, 0, (&raw mut mmi) as LPARAM);', []],
    ['let lparam = (&raw mut m).expose_provenance() as LPARAM;', []],
    ['DefSubclassProc(hwnd, message, wparam, lparam)', []],
    ['if lparam != 0 && lparam as usize > 0 {}', []],
    ['let walk = unsafe { &mut *(data as *mut Walk) };', []],
    ['let p = my_lparam as *mut u8; let q = lparams as *const u8;', []],
    ['let ptr = data as *const Cell<Option<(f32, f32)>>;', []],
    ['// was: &mut *(lparam as *mut RECT)', []],
    ['/// Never write `lparam as *const u16`; see nccalcsize.rs.', []],
    ['/* lparam as *mut RECT /* nested */ &*lparam */ let x = 1;', []],
    ['let s = "lparam as *mut RECT";', []],
    ['let s = r#"&mut *(lparam as *mut RECT)"#;', []],
    ['let s = b"lparam as *const u8\\" as *mut";', []],
];

// [path inside a scanned tree, test-only]
const PATHS = [
    ['placement_tests.rs', true],
    ['slot_tp_tests.rs', true],
    ['drop_target/tests.rs', true],
    ['windows_composition_tests.rs', true],
    ['windows_candidate_tests.rs', true],
    ['isolation_tests.rs', true],
    ['tests/probe.rs', true],
    ['frame.rs', false],
    ['resize_sync/gpu.rs', false],
    ['latest.rs', false],
    ['windows.rs', false],
    ['macos.rs', false],
];

function selfTest() {
    const failures = [];
    for (const [src, want] of SAMPLES) {
        const got = findViolations(src).map((v) => v.line);
        if (JSON.stringify(got) !== JSON.stringify(want)) {
            failures.push(`  ${JSON.stringify(src)}: flags lines ${JSON.stringify(got)}, want ${JSON.stringify(want)}`);
        }
    }
    for (const [rel, want] of PATHS) {
        if (isTestFile(rel) !== want) failures.push(`  ${rel}: test-only is ${!want}, want ${want}`);
    }
    if (failures.length > 0) {
        console.error(`check-win32-lparam-casts: self-test failed:\n${failures.join('\n')}`);
        return false;
    }
    console.log(`check-win32-lparam-casts: self-test passed (${SAMPLES.length} samples, ${PATHS.length} paths)`);
    return true;
}

function scan(repo) {
    let scanned = 0;
    const errors = [];
    const notes = [];
    for (const root of ROOTS) {
        const dir = join(repo, ...root.split('/'));
        let isDir = false;
        try {
            isDir = statSync(dir).isDirectory();
        } catch {
            isDir = false;
        }
        if (!isDir) {
            console.error(`check-win32-lparam-casts: ${root} is missing; update ROOTS if it moved`);
            return 2;
        }
        for (const path of rustFiles(dir)) {
            const rel = relative(repo, path).split(sep).join('/');
            const lines = readFileSync(path, 'utf8').replace(/\r\n/g, '\n').split('\n');
            const test = isTestFile(rel.slice(root.length + 1));
            if (!test) scanned++;
            for (const { line, rule } of findViolations(lines.join('\n'))) {
                const msg = `${rel}:${line}: ${rule.what}: ${lines[line - 1].trim()}`;
                (test ? notes : errors).push(msg);
            }
        }
    }
    if (scanned === 0) {
        console.error('check-win32-lparam-casts: no production .rs files under the scanned trees');
        return 2;
    }
    for (const note of notes) console.log(`note (test-only, not enforced): ${note}`);
    if (errors.length > 0) {
        for (const error of errors) console.error(`error: ${error}`);
        console.error(`check-win32-lparam-casts: ${errors.length} violation(s); ${FIX}`);
        return 1;
    }
    console.log(`check-win32-lparam-casts: ${scanned} production files in ${ROOTS.join(', ')}: 0 violations`);
    return 0;
}

function resolveRealPath(filePath) {
    const resolved = resolve(filePath);
    try {
        return realpathSync(resolved);
    } catch {
        return resolved;
    }
}

function isMain(metaUrl) {
    if (!process.argv[1]) return false;
    const invoked = resolveRealPath(process.argv[1]);
    const current = resolveRealPath(fileURLToPath(metaUrl));
    return process.platform === 'win32'
        ? invoked.toLowerCase() === current.toLowerCase()
        : invoked === current;
}

const self = fileURLToPath(import.meta.url);
if (isMain(import.meta.url)) {
    const args = process.argv.slice(2);
    const repo = args.find((a) => !a.startsWith('--')) ?? join(dirname(self), '..');
    if (!selfTest()) process.exit(1);
    if (!args.includes('--self-test')) process.exit(scan(repo));
}