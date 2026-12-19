#!/usr/bin/env node
// Android TLS bank convention: a lexical guard, run by .github/workflows/file-size.yml.
//
// Android targets (`*-linux-android*`) compile `std::thread_local!` with emulated TLS, allocating
// one Bionic `pthread_key_t` per static against a hard process-wide limit of 128 keys. Every
// Android-compiled production `thread_local!` in crates that can reach `rune_core::tls` (or
// `rune::tls`) must go through the single-key TLS bank (`rune_core::tls::thread_local!`,
// `rune::tls::thread_local!`, or `crate::tls::thread_local!` inside `rune-core`).
//
// What this script fails on, in Android-eligible production `.rs` files under `crates/`:
//   1. A direct `std::thread_local!` or `::std::thread_local!` invocation.
//   2. A bare `thread_local!` invocation whose enclosing inline module / block scope does not have
//      an unaliased `(rune_core|rune|crate)::tls::thread_local` import (or a `super::*` /
//      `super::thread_local` import resolving to one in an enclosing inline module).
//   3. A `thread_local!` qualified through any path other than
//      `(rune_core|rune|crate|super)::tls::thread_local`.
//
// Comments, string/char literals, `#[cfg(test)]` items, non-Android `#[cfg(...)]` blocks,
// `#[cfg(feature = "test-hooks")]` items, test files (`tests.rs`, `*_tests.rs`, `*_test.rs`,
// `tests/`), non-Android platform-specific paths, independent leaf/allocator crates (`procwatch`,
// `rune-perf`, `rune-wgsl`, `rune-wayland`), and `crates/rune-core/src/tls/{bank,mod}.rs` are
// excluded.
//
// Every run first checks the rule against built-in samples (`--self-test` runs only the samples).
//
// Usage: node scripts/check-android-tls.mjs [--self-test] [repo-root]

import { readdirSync, readFileSync, realpathSync, statSync } from 'node:fs';
import { dirname, join, relative, resolve, sep } from 'node:path';
import { fileURLToPath } from 'node:url';

import { blankNonCode } from './check-win32-lparam-casts.mjs';

const EXEMPT_CRATES = new Set([
    'procwatch', // runs inside GlobalAlloc
    'rune-perf', // never allocates
    'rune-wgsl', // independent leaf crate without rune-core
    'rune-wayland', // Linux/Wayland-only crate without rune-core
]);

const EXEMPT_FILES = new Set([
    'crates/rune-core/src/tls/bank.rs',
    'crates/rune-core/src/tls/mod.rs',
]);

// Modules excluded from Android builds by their parent `mod` declaration's `#[cfg(...)]`.
const NON_ANDROID_PARENT_MODS = [
    'crates/rune/src/tooling/test_alloc.rs', // #[cfg(test)] in tooling.rs (and GlobalAlloc)
    'crates/rune-core/src/time/page_clock.rs', // #[cfg(any(test, wasm32-unknown))] in time.rs
    'crates/rune-highlights/src/bridge.rs', // #[cfg(wasm32-unknown)] in lib.rs
    'crates/rune-mermaid/src/bridge.rs', // #[cfg(wasm32-unknown)] in lib.rs
    'crates/rune-host/src/input/cursor/os.rs', // #[cfg(not(any(ios, android)))] in cursor.rs
    'crates/rune-host/src/window/handler.rs', // #[cfg(not(any(wasm32, ios, android)))] in window/mod.rs
    'crates/rune-host/src/window/host/', // #[cfg(not(any(wasm32, ios, android)))] in window/mod.rs
    'crates/rune-render-core/src/dxbc.rs', // #[cfg(target_os = "windows")] in lib.rs
    'crates/rune-text-fonts/src/fonts/collate/unix.rs', // #[cfg(all(unix, not(apple), not(android)))]
    'crates/rune-text-fonts/src/fonts/platform_face.rs', // #[cfg(all(wasm32-unknown, web-browser))]
];

const NON_ANDROID_DIRS = new Set([
    'windows',
    'win32',
    'windows_format',
    'macos',
    'apple',
    'ios',
    'cocoa',
    'web',
    'web_math',
    'web_intl',
    'wasm',
    'webgpu',
    'metal',
    'wayland',
    'x11',
    'linux',
    'layer_shell',
]);

const NON_ANDROID_FILE_RE =
    /(?:^|_)(?:windows|win32|macos|mac|apple|ios|cocoa|web|wasm|wasm_host|wayland|x11|linux)\.rs$/;

const NON_ANDROID_BASENAMES = new Set([
    'direct_write.rs',
    'web_island.rs',
    'web_intl.rs',
    'web_worker.rs',
]);

const ALLOWED_PATHS = new Set([
    'rune_core::tls::thread_local',
    '::rune_core::tls::thread_local',
    'rune::tls::thread_local',
    '::rune::tls::thread_local',
    'crate::tls::thread_local',
    'super::tls::thread_local',
]);

const STD_PATHS = new Set([
    'std::thread_local',
    '::std::thread_local',
]);

const TLS_IMPORT_ROOTS = new Set(['rune_core', 'rune', 'crate']);

const FIX =
    'use rune_core::tls::thread_local! (or rune::tls::thread_local! in crates depending only on ' +
    'rune, or crate::tls::thread_local! inside rune-core) so Android shares one pthread_key_t';

const IDENT = /[A-Za-z0-9_]/;
const IDENT_START = /[A-Za-z_]/;

/**
 * Three-valued evaluation of a Rust `cfg(...)` expression for `target_os = "android"` prod builds.
 * Returns `true` (always matches Android), `false` (never matches Android), or `null` (unknown,
 * e.g. an arbitrary feature flag or `debug_assertions`).
 */
export function evalCfgForAndroid(expr) {
    const tokens = [];
    let i = 0;
    const n = expr.length;
    while (i < n) {
        const ch = expr[i];
        if (/\s/.test(ch)) {
            i++;
        } else if (ch === '(' || ch === ')' || ch === ',' || ch === '=') {
            tokens.push({ kind: ch, value: ch });
            i++;
        } else if (ch === '"') {
            let j = i + 1;
            let val = '';
            while (j < n && expr[j] !== '"') {
                if (expr[j] === '\\' && j + 1 < n) {
                    val += expr[j + 1];
                    j += 2;
                } else {
                    val += expr[j];
                    j++;
                }
            }
            if (j >= n) return null;
            tokens.push({ kind: 'str', value: val });
            i = j + 1;
        } else if (IDENT_START.test(ch)) {
            let j = i + 1;
            while (j < n && IDENT.test(expr[j])) j++;
            tokens.push({ kind: 'id', value: expr.slice(i, j) });
            i = j;
        } else {
            return null;
        }
    }

    let pos = 0;
    const peek = () => tokens[pos];
    const next = () => tokens[pos++];

    function parsePred() {
        const tok = next();
        if (!tok || tok.kind !== 'id') return null;
        const name = tok.value;

        if (peek()?.kind === '(') {
            next(); // '('
            const args = [];
            while (peek() && peek().kind !== ')') {
                args.push(parsePred());
                if (peek()?.kind === ',') next();
                else break;
            }
            if (peek()?.kind !== ')') return null;
            next(); // ')'

            if (name === 'not') {
                if (args.length !== 1 || args[0] === null) return null;
                return !args[0];
            }
            if (name === 'all') {
                let anyNull = false;
                for (const a of args) {
                    if (a === false) return false;
                    if (a === null) anyNull = true;
                }
                return anyNull ? null : true;
            }
            if (name === 'any') {
                let anyNull = false;
                for (const a of args) {
                    if (a === true) return true;
                    if (a === null) anyNull = true;
                }
                return anyNull ? null : false;
            }
            return null;
        }

        if (peek()?.kind === '=') {
            next(); // '='
            const rhs = next();
            if (!rhs || rhs.kind !== 'str') return null;
            const val = rhs.value;
            if (name === 'target_os') return val === 'android';
            if (name === 'target_family') return val === 'unix';
            if (name === 'target_arch') return val === 'wasm32' || val === 'wasm64' ? false : null;
            if (name === 'target_vendor') {
                return ['apple', 'pc', 'uwp', 'win7', 'sony', 'nintendo'].includes(val)
                    ? false
                    : null;
            }
            if (name === 'target_env') {
                return ['msvc', 'gnu', 'musl'].includes(val) ? false : null;
            }
            if (name === 'feature') return val === 'test-hooks' ? false : null;
            return null;
        }

        if (name === 'test' || name === 'windows' || name === 'miri' || name === 'false') {
            return false;
        }
        if (name === 'unix' || name === 'true') return true;
        return null;
    }

    const result = parsePred();
    return pos === tokens.length ? result : null;
}

/** Whether `rel` (a `/`-separated path relative to repo root) is exempt from enforcement. */
export function isExemptFile(rel) {
    if (EXEMPT_FILES.has(rel)) return true;
    for (const entry of NON_ANDROID_PARENT_MODS) {
        if (entry.endsWith('/') ? rel.startsWith(entry) : rel === entry) return true;
    }
    const parts = rel.split('/');
    if (parts[0] === 'crates' && parts.length >= 2 && EXEMPT_CRATES.has(parts[1])) return true;
    const dirs = parts.slice(0, -1);
    const name = parts[parts.length - 1];
    if (
        name === 'tests.rs' ||
        name === 'test.rs' ||
        name.endsWith('_tests.rs') ||
        name.endsWith('_test.rs') ||
        dirs.includes('tests') ||
        dirs.includes('benches') ||
        dirs.includes('examples')
    ) {
        return true;
    }
    if (dirs.some((d) => NON_ANDROID_DIRS.has(d))) return true;
    if (NON_ANDROID_BASENAMES.has(name) || NON_ANDROID_FILE_RE.test(name)) return true;
    return false;
}

function splitTopLevelCommas(inner) {
    const out = [];
    let depth = 0;
    let start = 0;
    for (let i = 0; i < inner.length; i++) {
        const ch = inner[i];
        if (ch === '{') depth++;
        else if (ch === '}') depth--;
        else if (ch === ',' && depth === 0) {
            out.push(inner.slice(start, i));
            start = i + 1;
        }
    }
    out.push(inner.slice(start));
    return out;
}

function parsePathSegments(raw) {
    return raw
        .split('::')
        .map((s) => s.trim())
        .filter((s) => s.length > 0);
}

/**
 * Inspects the tree after `use ` (without trailing `;`) and records any unaliased TLS-bank
 * import or `super::...` glob/item re-import into `scope`.
 */
function recordUseTree(rawTree, prefix, scope) {
    const tree = rawTree.trim();
    if (!tree) return;
    if (tree.startsWith('{')) {
        if (!tree.endsWith('}')) return;
        for (const item of splitTopLevelCommas(tree.slice(1, -1))) {
            recordUseTree(item, prefix, scope);
        }
        return;
    }
    const braceIdx = tree.indexOf('{');
    if (braceIdx >= 0) {
        if (!tree.endsWith('}')) return;
        const head = parsePathSegments(tree.slice(0, braceIdx));
        recordUseTree(tree.slice(braceIdx), prefix.concat(head), scope);
        return;
    }
    // Reject any aliased import (`thread_local as foo`, `thread_local as _`, etc.).
    if (/\s+as\b/.test(tree)) return;
    const segs = prefix.concat(parsePathSegments(tree));
    if (
        segs.length === 3 &&
        TLS_IMPORT_ROOTS.has(segs[0]) &&
        segs[1] === 'tls' &&
        segs[2] === 'thread_local'
    ) {
        scope.hasDirect = true;
        return;
    }
    if (segs.length >= 2) {
        const last = segs[segs.length - 1];
        if (last === '*' || last === 'thread_local') {
            if (segs.slice(0, -1).every((s) => s === 'super')) {
                scope.superDepths.add(segs.length - 1);
            }
        }
    }
}

function readPrecedingPath(code, start) {
    let i = start;
    const segments = [];
    let leadingColons = false;
    while (i > 0) {
        let j = i - 1;
        while (j >= 0 && /\s/.test(code[j])) j--;
        if (j < 1 || code[j] !== ':' || code[j - 1] !== ':') break;
        j -= 2;
        while (j >= 0 && /\s/.test(code[j])) j--;
        if (j < 0 || !IDENT.test(code[j])) {
            leadingColons = true;
            break;
        }
        const segEnd = j + 1;
        while (j >= 0 && IDENT.test(code[j])) j--;
        segments.unshift(code.slice(j + 1, segEnd));
        i = j + 1;
    }
    segments.push('thread_local');
    return (leadingColons ? '::' : '') + segments.join('::');
}

function lineNumberAt(code, index) {
    let line = 1;
    for (let i = 0; i < index; i++) {
        if (code[i] === '\n') line++;
    }
    return line;
}

function prevNonSpaceChar(code, index) {
    let j = index - 1;
    while (j >= 0 && /\s/.test(code[j])) j--;
    return j >= 0 ? code[j] : '';
}

function nextNonSpaceIndex(code, index) {
    let j = index;
    while (j < code.length && /\s/.test(code[j])) j++;
    return j;
}

/** 1-based line numbers and reasons for non-bank `thread_local!` invocations in `src`. */
export function findViolations(src) {
    const code = blankNonCode(src);
    const n = code.length;
    const candidates = [];

    const scopes = [{ id: 0, parentId: null, isMod: true, hasDirect: false, superDepths: new Set() }];
    const scopeStack = [0];
    const braceStack = [];

    let pendingExcluded = false;
    let sawFatArrow = false;
    let excludedDepth = 0;
    let parenDepth = 0;
    let bracketDepth = 0;
    let headerTokens = [];
    let i = 0;

    while (i < n) {
        const ch = code[i];

        if (ch === '#') {
            let j = i + 1;
            while (j < n && /\s/.test(code[j])) j++;
            let inner = false;
            if (j < n && code[j] === '!') {
                inner = true;
                j++;
                while (j < n && /\s/.test(code[j])) j++;
            }
            if (j < n && code[j] === '[') {
                let depth = 1;
                let k = j + 1;
                while (k < n && depth > 0) {
                    if (code[k] === '[') depth++;
                    else if (code[k] === ']') depth--;
                    k++;
                }
                const rawInner = src.slice(j + 1, k - 1).trim();
                const cfgMatch = /^cfg\s*\(([\s\S]*)\)$/.exec(rawInner);
                if (cfgMatch && evalCfgForAndroid(cfgMatch[1]) === false) {
                    if (inner) {
                        if (braceStack.length === 0) return [];
                        if (!braceStack[braceStack.length - 1]) {
                            braceStack[braceStack.length - 1] = true;
                            excludedDepth++;
                        }
                    } else if (parenDepth === 0 && bracketDepth === 0) {
                        pendingExcluded = true;
                        sawFatArrow = false;
                    }
                }
                i = k;
                continue;
            }
        }

        if (ch === '=' && i + 1 < n && code[i + 1] === '>') {
            if (parenDepth === 0 && bracketDepth === 0 && pendingExcluded) sawFatArrow = true;
            headerTokens = [];
            i += 2;
            continue;
        }

        if (ch === '(') {
            parenDepth++;
            headerTokens = [];
            i++;
            continue;
        }
        if (ch === ')') {
            if (parenDepth > 0) parenDepth--;
            headerTokens = [];
            i++;
            continue;
        }
        if (ch === '[') {
            bracketDepth++;
            headerTokens = [];
            i++;
            continue;
        }
        if (ch === ']') {
            if (bracketDepth > 0) bracketDepth--;
            headerTokens = [];
            i++;
            continue;
        }
        if (ch === '{') {
            const topLevel = parenDepth === 0 && bracketDepth === 0;
            const isExcl = topLevel && pendingExcluded;
            const isMod = topLevel && headerTokens.length === 2 && headerTokens[0] === 'mod';
            const parentId = scopeStack[scopeStack.length - 1];
            const id = scopes.length;
            scopes.push({ id, parentId, isMod, hasDirect: false, superDepths: new Set() });
            scopeStack.push(id);
            braceStack.push(isExcl);
            if (isExcl) {
                excludedDepth++;
                pendingExcluded = false;
                sawFatArrow = false;
            }
            headerTokens = [];
            i++;
            continue;
        }
        if (ch === '}') {
            if (braceStack.length > 0 && braceStack.pop()) excludedDepth--;
            if (scopeStack.length > 1) scopeStack.pop();
            if (parenDepth === 0 && bracketDepth === 0) {
                pendingExcluded = false;
                sawFatArrow = false;
            }
            headerTokens = [];
            i++;
            continue;
        }
        if (ch === ';' && parenDepth === 0 && bracketDepth === 0) {
            pendingExcluded = false;
            sawFatArrow = false;
            headerTokens = [];
            i++;
            continue;
        }
        if (ch === ',' && parenDepth === 0 && bracketDepth === 0 && sawFatArrow) {
            pendingExcluded = false;
            sawFatArrow = false;
            headerTokens = [];
            i++;
            continue;
        }

        if (IDENT_START.test(ch) && (i === 0 || !IDENT.test(code[i - 1]))) {
            let j = i + 1;
            let raw = false;
            if (ch === 'r' && i + 2 < n && code[i + 1] === '#' && IDENT_START.test(code[i + 2])) {
                raw = true;
                j = i + 3;
            }
            while (j < n && IDENT.test(code[j])) j++;
            const word = code.slice(i, j);
            const prevCh = prevNonSpaceChar(code, i);
            const isQualified = prevCh === ':' || prevCh === '.';

            if (!raw && word === 'use' && !isQualified && parenDepth === 0 && bracketDepth === 0) {
                const afterIdx = nextNonSpaceIndex(code, j);
                const afterCh = afterIdx < n ? code[afterIdx] : '';
                // Skip Rust 2024 precise-capturing bounds (`impl Trait + use<'a>`).
                if (afterCh && (IDENT_START.test(afterCh) || afterCh === ':' || afterCh === '{')) {
                    let k = afterIdx;
                    let useBraces = 0;
                    while (k < n) {
                        const c = code[k];
                        if (c === '{') useBraces++;
                        else if (c === '}') {
                            if (useBraces === 0) break;
                            useBraces--;
                        } else if (c === ';' && useBraces === 0) {
                            break;
                        }
                        k++;
                    }
                    if (k < n && code[k] === ';') {
                        if (excludedDepth === 0 && !pendingExcluded) {
                            const curScope = scopes[scopeStack[scopeStack.length - 1]];
                            recordUseTree(code.slice(afterIdx, k), [], curScope);
                        }
                        pendingExcluded = false;
                        sawFatArrow = false;
                        headerTokens = [];
                        i = k + 1;
                        continue;
                    }
                }
            }

            if (!raw && word === 'thread_local') {
                const bangIdx = nextNonSpaceIndex(code, j);
                if (bangIdx < n && code[bangIdx] === '!' && code[bangIdx + 1] !== '=') {
                    if (excludedDepth === 0 && !pendingExcluded) {
                        const path = readPrecedingPath(code, i);
                        candidates.push({
                            index: i,
                            path,
                            scopeId: scopeStack[scopeStack.length - 1],
                        });
                    }
                }
            }

            if (parenDepth === 0 && bracketDepth === 0) {
                if (isQualified || headerTokens.length >= 2) {
                    headerTokens = [];
                } else if (word === 'pub' && !raw) {
                    headerTokens = [];
                } else if (headerTokens.length === 0) {
                    if (word === 'mod' && !raw) headerTokens.push('mod');
                } else if (headerTokens[0] === 'mod') {
                    headerTokens.push(word);
                }
            }

            i = j;
            continue;
        }

        if (!/\s/.test(ch)) headerTokens = [];
        i++;
    }

    if (candidates.length === 0) return [];

    function enclosingMod(scopeId) {
        let cur = scopeId;
        while (cur !== null && !scopes[cur].isMod) cur = scopes[cur].parentId;
        return cur;
    }

    function scopeHasTls(scopeId) {
        if (scopeId === null) return false;
        const s = scopes[scopeId];
        if (s.resolved !== undefined) return s.resolved;
        s.resolved = false;
        if (s.hasDirect) {
            s.resolved = true;
            return true;
        }
        const baseMod = enclosingMod(scopeId);
        for (const depth of s.superDepths) {
            let target = baseMod;
            for (let d = 0; d < depth && target !== null; d++) {
                target = enclosingMod(scopes[target].parentId);
            }
            if (target !== null && scopeHasTls(target)) {
                s.resolved = true;
                return true;
            }
        }
        // Inline modules (`mod ident { ... }`) start a fresh scope and do not inherit imports;
        // regular blocks (functions, impls, control-flow blocks) inherit their enclosing scope.
        if (!s.isMod && scopeHasTls(s.parentId)) {
            s.resolved = true;
            return true;
        }
        return false;
    }

    const violations = [];
    for (const { index, path, scopeId } of candidates) {
        if (ALLOWED_PATHS.has(path)) continue;
        if (path === 'thread_local' && scopeHasTls(scopeId)) continue;
        const what = STD_PATHS.has(path)
            ? `calls ${path}! directly instead of the Android TLS bank`
            : path === 'thread_local'
              ? 'uses bare thread_local! without an unaliased in-scope (rune_core|rune|crate)::tls::thread_local import'
              : `calls ${path}! instead of the Android TLS bank`;
        violations.push({ line: lineNumberAt(code, index), what });
    }
    return violations;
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

const SAMPLES = [
    ['thread_local! { static X: u8 = 0; }', [1]],
    ['std::thread_local! { static X: u8 = 0; }', [1]],
    ['::std::thread_local! { static X: u8 = 0; }', [1]],
    ['use rune_core::tls::thread_local;\nstd::thread_local! { static X: u8 = 0; }', [2]],
    ['use rune_core::tls::thread_local;\nthread_local! { static X: u8 = 0; }', []],
    ['use rune::tls::{LocalKey, thread_local};\nthread_local! { static X: u8 = 0; }', []],
    ['use crate::tls::thread_local;\nthread_local! { static X: u8 = 0; }', []],
    ['use rune_core::{fx::FxHashMap, tls::thread_local};\nthread_local! { static X: u8 = 0; }', []],
    ['use rune_core::tls::thread_local as foo;\nthread_local! { static X: u8 = 0; }', [2]],
    ['use rune_core::tls::{thread_local as foo};\nthread_local! { static X: u8 = 0; }', [2]],
    ['use rune_core::tls::thread_local as _;\nthread_local! { static X: u8 = 0; }', [2]],
    ['use rune_core::tls::{other::thread_local};\nthread_local! { static X: u8 = 0; }', [2]],
    ['mod a { use rune_core::tls::thread_local; }\nmod b {\n    thread_local! { static X: u8 = 0; }\n}', [3]],
    ['mod a { use rune_core::tls::thread_local; }\nthread_local! { static X: u8 = 0; }', [2]],
    ['use rune_core::tls::thread_local;\nmod a {\n    thread_local! { static X: u8 = 0; }\n}', [3]],
    ['use rune_core::tls::thread_local;\npub mod a {\n    use super::*;\n    thread_local! { static X: u8 = 0; }\n}', []],
    ['use rune_core::tls::thread_local;\nmod a {\n    use super::thread_local;\n    thread_local! { static X: u8 = 0; }\n}', []],
    ['use rune_core::tls::thread_local;\nmod a {\n    use super::{thread_local as tl};\n    thread_local! { static X: u8 = 0; }\n}', [4]],
    ['use rune_core::tls::thread_local;\nmod a {\n    use super::{other::*};\n    thread_local! { static X: u8 = 0; }\n}', [4]],
    ['fn f() {\n    use rune_core::tls::thread_local;\n    thread_local! { static X: u8 = 0; }\n}', []],
    ['fn f() { use rune_core::tls::thread_local; }\nfn g() {\n    thread_local! { static X: u8 = 0; }\n}', [3]],
    ['fn f() {\n    use rune_core::tls::thread_local;\n    mod inner { use super::*; thread_local! { static X: u8 = 0; } }\n}', [3]],
    ['use rune_core::tls::thread_local;\nfn f() {\n    mod inner { use super::*; thread_local! { static X: u8 = 0; } }\n}', []],
    ['use rune_core::tls::thread_local;\nfn f<T>() -> impl Copy + use<T> {\n    thread_local! { static X: u8 = 0; }\n    0u8\n}', []],
    ['fn f<T>() -> impl Copy + use<T> {\n    thread_local! { static X: u8 = 0; }\n    0u8\n}', [2]],
    ['rune_core::tls::thread_local! { static X: u8 = 0; }', []],
    ['::rune_core::tls::thread_local! { static X: u8 = 0; }', []],
    ['rune::tls::thread_local! { static X: u8 = 0; }', []],
    ['crate::tls::thread_local! { static X: u8 = 0; }', []],
    ['super::tls::thread_local! { static X: u8 = 0; }', []],
    ['#[cfg(test)]\nthread_local! { static X: u8 = 0; }', []],
    ['#[cfg(test)]\nstd::thread_local! { static X: u8 = 0; }', []],
    ['#[cfg(test)]\nmod tests {\n    thread_local! { static X: u8 = 0; }\n}', []],
    ['#[cfg(test)]\nmod tests;\nthread_local! { static X: u8 = 0; }', [3]],
    ['#[cfg(target_os = "windows")]\nthread_local! { static X: u8 = 0; }', []],
    ['#[cfg(target_os = "macos")]\nfn f() {\n    thread_local! { static X: u8 = 0; }\n}', []],
    ['#[cfg(target_os = "ios")]\nthread_local! { static X: u8 = 0; }', []],
    ['#[cfg(target_os = "linux")]\nmod m { std::thread_local! { static X: u8 = 0; } }', []],
    ['#[cfg(target_arch = "wasm32")]\nthread_local! { static X: u8 = 0; }', []],
    ['#[cfg(target_vendor = "apple")]\nthread_local! { static X: u8 = 0; }', []],
    ['#[cfg(not(target_os = "android"))]\nthread_local! { static X: u8 = 0; }', []],
    ['#[cfg(not(unix))]\nthread_local! { static X: u8 = 0; }', []],
    ['#[cfg(feature = "test-hooks")]\nthread_local! { static X: u8 = 0; }', []],
    ['#[cfg(any(test, feature = "test-hooks"))]\nthread_local! { static X: u8 = 0; }', []],
    ['#[cfg(not(target_arch = "wasm32"))]\nthread_local! { static X: u8 = 0; }', [2]],
    ['#[cfg(all(feature = "runtime", not(target_arch = "wasm32")))]\nthread_local! { static X: u8 = 0; }', [2]],
    ['#[cfg(target_os = "android")]\nthread_local! { static X: u8 = 0; }', [2]],
    ['#[cfg(not(any(windows, target_os = "macos", target_os = "ios", all(unix, not(target_vendor = "apple"), not(target_os = "android")),)))]\nfn f() { thread_local! { static X: u8 = 0; } }', [2]],
    ['fn f() {\n    #[cfg(target_arch = "wasm32")]\n    { thread_local! { static X: u8 = 0; } }\n    thread_local! { static Y: u8 = 0; }\n}', [4]],
    ['#![cfg(target_os = "macos")]\nthread_local! { static X: u8 = 0; }', []],
    ['#[cfg(test)]\nuse rune_core::tls::thread_local;\nthread_local! { static X: u8 = 0; }', [3]],
    ['#[cfg(target_os = "android")]\nuse rune_core::tls::thread_local;\nthread_local! { static X: u8 = 0; }', []],
    ['#[cfg(target_os = "windows")]\nfn f<A>() where A: Copy, B: Clone { thread_local! { static X: u8 = 0; } }', []],
    ['fn f(x: u8) { match x { #[cfg(target_os = "windows")] 0 => 1, _ => { thread_local! { static X: u8 = 0; } 2 } }; }', [1]],
    ['struct S {\n    #[cfg(target_os = "windows")]\n    a: u8,\n}\nthread_local! { static X: u8 = 0; }', [5]],
    ['// thread_local! { static X: u8 = 0; }', []],
    ['/// `std::thread_local! { static X: u8 = 0; }`', []],
    ['/* thread_local! { /* nested */ std::thread_local! {} } */', []],
    ['let s = "thread_local! { static X: u8 = 0; }";', []],
    ['let s = r#"std::thread_local! { static X: u8 = 0; }"#;', []],
    ['$crate::__rune_thread_local! { $($rest)* }', []],
    ['my_thread_local! { static X: u8 = 0; }', []],
];

const PATHS = [
    ['crates/rune-core/src/tls/bank.rs', true],
    ['crates/rune-core/src/tls/mod.rs', true],
    ['crates/procwatch/src/alloc.rs', true],
    ['crates/rune-perf/src/lib.rs', true],
    ['crates/rune-wgsl/src/check/tex_builtins.rs', true],
    ['crates/rune-wayland/src/dispatch.rs', true],
    ['crates/rune-edit/src/foo_tests.rs', true],
    ['crates/rune-edit/src/foo_test.rs', true],
    ['crates/rune-edit/src/tests.rs', true],
    ['crates/rune-edit/tests/integration.rs', true],
    ['crates/rune-a11y/src/windows/context.rs', true],
    ['crates/rune-a11y/src/macos/adapter.rs', true],
    ['crates/rune-shell/src/native_view/ios/focus.rs', true],
    ['crates/rune-shell/src/native_view/linux/x11.rs', true],
    ['crates/rune-host/src/platform/win32/frame.rs', true],
    ['crates/rune-host/src/platform/wayland/flash.rs', true],
    ['crates/rune/src/platform/web/page.rs', true],
    ['crates/rune-spell/src/wasm_host.rs', true],
    ['crates/rune-host/src/window/host/draw/quiet.rs', true],
    ['crates/rune-text-fonts/src/fonts/collate/unix.rs', true],
    ['crates/rune-text-fonts/src/fonts/collate.rs', false],
    ['crates/rune-a11y/src/long_text.rs', false],
    ['crates/rune-headless/src/table/builder.rs', false],
    ['crates/rune-perf-monitor/src/ui/charts.rs', false],
    ['crates/rune-render-core/src/build_obs.rs', false],
];

function selfTest() {
    const failures = [];
    for (const [src, want] of SAMPLES) {
        const got = findViolations(src).map((v) => v.line);
        if (JSON.stringify(got) !== JSON.stringify(want)) {
            failures.push(
                `  ${JSON.stringify(src)}: flags lines ${JSON.stringify(got)}, want ${JSON.stringify(want)}`,
            );
        }
    }
    for (const [rel, want] of PATHS) {
        if (isExemptFile(rel) !== want) {
            failures.push(`  ${rel}: exempt is ${!want}, want ${want}`);
        }
    }
    if (failures.length > 0) {
        console.error(`check-android-tls: self-test failed:\n${failures.join('\n')}`);
        return false;
    }
    console.log(
        `check-android-tls: self-test passed (${SAMPLES.length} samples, ${PATHS.length} paths)`,
    );
    return true;
}

function scan(repo) {
    const cratesDir = join(repo, 'crates');
    let isDir = false;
    try {
        isDir = statSync(cratesDir).isDirectory();
    } catch {
        isDir = false;
    }
    if (!isDir) {
        console.error('check-android-tls: crates/ directory is missing');
        return 2;
    }
    let scanned = 0;
    const errors = [];
    for (const path of rustFiles(cratesDir)) {
        const rel = relative(repo, path).split(sep).join('/');
        if (isExemptFile(rel)) continue;
        scanned++;
        const src = readFileSync(path, 'utf8').replace(/\r\n/g, '\n');
        if (!src.includes('thread_local')) continue;
        const lines = src.split('\n');
        for (const { line, what } of findViolations(src)) {
            errors.push(`${rel}:${line}: ${what}: ${lines[line - 1].trim()}`);
        }
    }
    if (scanned === 0) {
        console.error('check-android-tls: no production .rs files found under crates/');
        return 2;
    }
    if (errors.length > 0) {
        for (const error of errors) console.error(`error: ${error}`);
        console.error(`check-android-tls: ${errors.length} violation(s); ${FIX}`);
        return 1;
    }
    console.log(`check-android-tls: ${scanned} production files under crates/: 0 violations`);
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
