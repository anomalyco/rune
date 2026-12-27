#!/usr/bin/env node
// Zero-dependency WebAssembly section + name-section size analyzer for scripts/web-build.sh.
// Works under Node.js and Bun; exports pure functions for unit tests and runs as a CLI directly.

import { execFileSync } from 'node:child_process';
import { existsSync, readFileSync, realpathSync, writeFileSync } from 'node:fs';
import { basename, dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { brotliCompressSync, constants as zlibConstants, gzipSync } from 'node:zlib';

export const WASM_MAGIC = new Uint8Array([0x00, 0x61, 0x73, 0x6d]);
export const WASM_VERSION = new Uint8Array([0x01, 0x00, 0x00, 0x00]);
export const SECTION_NAMES = {
    0: 'custom', 1: 'type', 2: 'import', 3: 'function', 4: 'table', 5: 'memory',
    6: 'global', 7: 'export', 8: 'start', 9: 'element', 10: 'code', 11: 'data',
    12: 'datacount', 13: 'tag',
};
// Crates that make up Rune's `text-full` shaping, font, layout, and rasterization stack.
// Shared runtime crates (such as `rune_core`, `rune_image`, `rune_paint`, and `rune_svg`) are
// excluded so the subtotal reflects text-stack code specifically.
export const TEXT_FULL_CRATES = Object.freeze([
    'rune_font',
    'rune_justify',
    'rune_text',
    'rune_text_fonts',
    'rune_text_raster',
    'rune_text_types',
    'rune_unicode',
]);
const TEXT_FULL_CRATE_SET = new Set(TEXT_FULL_CRATES);

const utf8Decoder = new TextDecoder('utf-8', { fatal: false });

export function readVarUint32(bytes, offset, end = bytes.length) {
    let value = 0;
    let shift = 0;
    let pos = offset;
    for (let i = 0; i < 5; i++) {
        if (pos >= end) throw new Error(`Truncated WebAssembly LEB128 at offset ${offset}`);
        const byte = bytes[pos++];
        if (i === 4 && (byte & 0xf0) !== 0) {
            throw new Error(`Malformed WebAssembly LEB128 (u32 overflow) at offset ${offset}`);
        }
        value |= (byte & 0x7f) << shift;
        if ((byte & 0x80) === 0) return { value: value >>> 0, nextOffset: pos };
        shift += 7;
    }
    throw new Error(`Malformed WebAssembly LEB128 (>5 bytes) at offset ${offset}`);
}

function skipVarLeb(bytes, offset, end, maxBytes = 10) {
    let pos = offset;
    for (let i = 0; i < maxBytes; i++) {
        if (pos >= end) throw new Error(`Truncated WebAssembly LEB128 at offset ${offset}`);
        if ((bytes[pos++] & 0x80) === 0) return pos;
    }
    throw new Error(`Malformed WebAssembly LEB128 (>${maxBytes} bytes) at offset ${offset}`);
}

function validateHeader(bytes) {
    if (!(bytes instanceof Uint8Array)) throw new TypeError('Expected Uint8Array for WebAssembly binary');
    if (bytes.length < 8) throw new Error(`Invalid WebAssembly binary: too short (${bytes.length} bytes)`);
    for (let i = 0; i < 4; i++) {
        if (bytes[i] !== WASM_MAGIC[i]) throw new Error('Invalid WebAssembly binary: bad magic header');
    }
    for (let i = 0; i < 4; i++) {
        if (bytes[4 + i] !== WASM_VERSION[i]) throw new Error('Invalid WebAssembly binary: unsupported version');
    }
}

function skipValType(bytes, offset, end) {
    if (offset >= end) throw new Error(`Truncated WebAssembly value type at offset ${offset}`);
    const tag = bytes[offset++];
    // Typed reference types (0x63 ref null ht, 0x64 ref ht) carry a signed LEB128 heap type.
    return (tag === 0x63 || tag === 0x64) ? skipVarLeb(bytes, offset, end, 5) : offset;
}

function skipLimits(bytes, offset, end) {
    if (offset >= end) throw new Error(`Truncated WebAssembly limits at offset ${offset}`);
    const flags = bytes[offset++];
    const maxLeb = (flags & 0x04) !== 0 ? 10 : 5;
    let pos = skipVarLeb(bytes, offset, end, maxLeb);
    if ((flags & 0x01) !== 0) pos = skipVarLeb(bytes, pos, end, maxLeb);
    return pos;
}

function parseImportSection(bytes, start, end) {
    let { value: count, nextOffset: pos } = readVarUint32(bytes, start, end);
    let importedFuncCount = 0;
    for (let i = 0; i < count; i++) {
        const modLen = readVarUint32(bytes, pos, end);
        pos = modLen.nextOffset + modLen.value;
        if (pos > end) throw new Error(`Truncated WebAssembly import module name at offset ${modLen.nextOffset}`);
        const fieldLen = readVarUint32(bytes, pos, end);
        pos = fieldLen.nextOffset + fieldLen.value;
        if (pos >= end) throw new Error(`Truncated WebAssembly import field at offset ${fieldLen.nextOffset}`);
        const kind = bytes[pos++];
        if (kind === 0x00) {
            importedFuncCount++;
            pos = readVarUint32(bytes, pos, end).nextOffset;
        } else if (kind === 0x01) {
            pos = skipLimits(bytes, skipValType(bytes, pos, end), end);
        } else if (kind === 0x02) {
            pos = skipLimits(bytes, pos, end);
        } else if (kind === 0x03) {
            pos = skipValType(bytes, pos, end);
            if (pos >= end) throw new Error(`Truncated WebAssembly global mutability at offset ${pos}`);
            pos++;
        } else if (kind === 0x04) {
            if (pos >= end) throw new Error(`Truncated WebAssembly tag attribute at offset ${pos}`);
            pos = readVarUint32(bytes, pos + 1, end).nextOffset;
        } else {
            throw new Error(`Unknown WebAssembly import kind 0x${kind.toString(16)} at offset ${pos - 1}`);
        }
    }
    return importedFuncCount;
}

function parseCodeSection(bytes, start, end) {
    const { value: count, nextOffset } = readVarUint32(bytes, start, end);
    let pos = nextOffset;
    const bodies = [];
    for (let i = 0; i < count; i++) {
        const entryStart = pos;
        const { value: bodySize, nextOffset: bodyStart } = readVarUint32(bytes, pos, end);
        const bodyEnd = bodyStart + bodySize;
        if (bodyEnd > end) throw new Error(`Truncated WebAssembly code body ${i} at offset ${entryStart}`);
        bodies.push({ localIndex: i, bodyOffset: bodyStart, bodySize, totalSize: bodyEnd - entryStart });
        pos = bodyEnd;
    }
    return bodies;
}

function parseNameSection(bytes, start, end) {
    const funcNames = new Map();
    let pos = start;
    while (pos < end) {
        const subId = bytes[pos++];
        const { value: subSize, nextOffset: subStart } = readVarUint32(bytes, pos, end);
        const subEnd = subStart + subSize;
        if (subEnd > end) throw new Error(`Truncated WebAssembly name subsection ${subId} at offset ${pos - 1}`);
        if (subId === 1) {
            const { value: count, nextOffset } = readVarUint32(bytes, subStart, subEnd);
            let cur = nextOffset;
            for (let i = 0; i < count; i++) {
                const idx = readVarUint32(bytes, cur, subEnd);
                const len = readVarUint32(bytes, idx.nextOffset, subEnd);
                const nameEnd = len.nextOffset + len.value;
                if (nameEnd > subEnd) throw new Error(`Truncated WebAssembly function name at offset ${len.nextOffset}`);
                funcNames.set(idx.value, utf8Decoder.decode(bytes.subarray(len.nextOffset, nameEnd)));
                cur = nameEnd;
            }
        }
        pos = subEnd;
    }
    return funcNames;
}

const LEGACY_ESCAPES = [
    ['$SP$', '@'], ['$BP$', '*'], ['$RF$', '&'], ['$LT$', '<'],
    ['$GT$', '>'], ['$LP$', '('], ['$RP$', ')'], ['$C$', ','],
];

function decodeLegacyComponent(raw) {
    let s = raw.startsWith('_$') ? raw.slice(1) : raw;
    for (const [esc, ch] of LEGACY_ESCAPES) {
        if (s.includes(esc)) s = s.replaceAll(esc, ch);
    }
    s = s.replace(/\$u([0-9a-fA-F]{2,6})\$/g, (m, hex) => {
        const cp = Number.parseInt(hex, 16);
        return Number.isFinite(cp) && cp <= 0x10ffff ? String.fromCodePoint(cp) : m;
    });
    return s.replaceAll('..', '::');
}

function demangleLegacyRust(raw) {
    const start = raw.startsWith('_ZN') ? 3 : raw.startsWith('ZN') ? 2 : -1;
    if (start < 0 || !raw.endsWith('E')) return null;
    let pos = start;
    const end = raw.length - 1;
    const parts = [];
    while (pos < end) {
        const lenStart = pos;
        while (pos < end && raw.charCodeAt(pos) >= 48 && raw.charCodeAt(pos) <= 57) pos++;
        if (pos === lenStart) return null;
        const len = Number.parseInt(raw.slice(lenStart, pos), 10);
        if (!Number.isFinite(len) || pos + len > end) return null;
        parts.push(decodeLegacyComponent(raw.slice(pos, pos + len)));
        pos += len;
    }
    if (parts.length === 0) return null;
    if (/^h[0-9a-f]{16}$/.test(parts[parts.length - 1])) parts.pop();
    return parts.join('::');
}

function readV0Base62(s, pos) {
    if (pos >= s.length) return null;
    if (s[pos] === '_') return { value: 0, next: pos + 1 };
    let val = 0;
    let cur = pos;
    while (cur < s.length && s[cur] !== '_') {
        const code = s.charCodeAt(cur);
        let digit;
        if (code >= 48 && code <= 57) digit = code - 48;
        else if (code >= 97 && code <= 122) digit = 10 + (code - 97);
        else if (code >= 65 && code <= 90) digit = 36 + (code - 65);
        else return null;
        val = val * 62 + digit;
        cur++;
    }
    return (cur < s.length && s[cur] === '_') ? { value: val + 1, next: cur + 1 } : null;
}

function readV0Ident(s, pos) {
    let cur = pos;
    if (s[cur] === 's') {
        const dis = readV0Base62(s, cur + 1);
        if (!dis) return null;
        cur = dis.next;
    }
    if (s[cur] === 'u') cur++;
    const lenStart = cur;
    while (cur < s.length && s.charCodeAt(cur) >= 48 && s.charCodeAt(cur) <= 57) cur++;
    if (cur === lenStart) return null;
    const len = Number.parseInt(s.slice(lenStart, cur), 10);
    if (s[cur] === '_') cur++;
    if (!Number.isFinite(len) || cur + len > s.length) return null;
    return { text: s.slice(cur, cur + len), next: cur + len };
}

function demangleV0Rust(raw) {
    if (!raw.startsWith('_R')) return null;
    const body = raw.slice(2);
    if (body.length === 0 || (body.charCodeAt(0) >= 48 && body.charCodeAt(0) <= 57)) return null;

    function parsePath(pos, depth) {
        if (depth > 32 || pos >= body.length) return null;
        const tag = body[pos++];
        if (tag === 'C') {
            const id = readV0Ident(body, pos);
            return id ? { text: id.text, next: id.next } : null;
        }
        if (tag === 'N') {
            if (pos >= body.length) return null;
            const ns = body[pos++];
            const parent = parsePath(pos, depth + 1);
            if (!parent) return null;
            const id = readV0Ident(body, parent.next);
            if (!id) return null;
            const leaf = ns === 'C' ? '{closure}' : ns === 'S' ? `{shim:${id.text}}` : id.text;
            return { text: leaf ? `${parent.text}::${leaf}` : parent.text, next: id.next };
        }
        if (tag === 'I' || tag === 'M') {
            const inner = parsePath(pos, depth + 1);
            return inner ? { text: inner.text, next: inner.next } : null;
        }
        if (tag === 'B') {
            const ref = readV0Base62(body, pos);
            if (!ref || ref.value >= pos - 1) return null;
            const target = parsePath(ref.value, depth + 1);
            return target ? { text: target.text, next: ref.next } : null;
        }
        return null;
    }

    const parsed = parsePath(0, 0);
    if (parsed && parsed.text) return parsed.text;

    const crateMatch = body.match(/C(?:s[0-9a-zA-Z]*_)?(?:u)?([1-9]\d*)_?([A-Za-z_][A-Za-z0-9_]*)/);
    if (crateMatch) {
        const len = Number.parseInt(crateMatch[1], 10);
        const ident = crateMatch[2].slice(0, len);
        if (ident.length === len) return `${ident}::${raw}`;
    }
    return null;
}

const V0_CRATE_DISAMBIGUATOR_RE = /([A-Za-z_][A-Za-z0-9_]*)\[[0-9a-f]{1,16}\](?=::)/g;
const TYPE_PREFIX_RE = /^(?:#\[splat\]\s+|&(?:'[A-Za-z0-9_]+\s+)?(?:mut\s+)?|\*(?:const|mut)\s+|(?:dyn|impl)\s+|for<[^>]*>\s+|[\[(]\s*)+/;

function matchCharLiteralEnd(s, i) {
    if (i + 2 >= s.length) return -1;
    if (s[i + 1] === '\\') {
        const next = s[i + 2];
        if (next === 'x') {
            if (i + 5 < s.length && /^[0-9a-fA-F]{2}$/.test(s.slice(i + 3, i + 5)) && s[i + 5] === "'") {
                return i + 5;
            }
            return -1;
        }
        if (next === 'u' && s[i + 3] === '{') {
            const closeBrace = s.indexOf('}', i + 4);
            if (closeBrace > i + 4 && closeBrace - (i + 4) <= 8 && s[closeBrace + 1] === "'") {
                return closeBrace + 1;
            }
            return -1;
        }
        return i + 3 < s.length && s[i + 3] === "'" ? i + 3 : -1;
    }
    if (s[i + 1] === "'") return -1;
    const cp = s.codePointAt(i + 1);
    const step = cp !== undefined && cp > 0xffff ? 2 : 1;
    return i + 1 + step < s.length && s[i + 1 + step] === "'" ? i + 1 + step : -1;
}

function stripV0CrateDisambiguators(s) {
    if (!s.includes('[')) return s;
    if (!s.includes('"') && !s.includes("'")) {
        return s.replace(V0_CRATE_DISAMBIGUATOR_RE, '$1');
    }
    let out = '';
    let segStart = 0;
    let i = 0;
    while (i < s.length) {
        const ch = s[i];
        if (ch === '"') {
            if (i > segStart) out += s.slice(segStart, i).replace(V0_CRATE_DISAMBIGUATOR_RE, '$1');
            const litStart = i;
            i++;
            while (i < s.length) {
                if (s[i] === '\\') {
                    i += 2;
                    continue;
                }
                if (s[i] === '"') {
                    i++;
                    break;
                }
                i++;
            }
            out += s.slice(litStart, i);
            segStart = i;
            continue;
        }
        if (ch === "'") {
            const end = matchCharLiteralEnd(s, i);
            if (end > i) {
                if (i > segStart) out += s.slice(segStart, i).replace(V0_CRATE_DISAMBIGUATOR_RE, '$1');
                out += s.slice(i, end + 1);
                i = end + 1;
                segStart = i;
                continue;
            }
        }
        i++;
    }
    if (segStart < s.length) {
        out += s.slice(segStart).replace(V0_CRATE_DISAMBIGUATOR_RE, '$1');
    }
    return out;
}

export function demangleRustSymbol(raw) {
    if (!raw) return '<unnamed>';
    const demangled = demangleLegacyRust(raw) ?? demangleV0Rust(raw) ?? raw.replace(/::h[0-9a-f]{16}$/, '');
    return stripV0CrateDisambiguators(demangled);
}

function findMatchingAngle(s) {
    if (!s.startsWith('<')) return null;
    let depth = 0;
    let topAsIdx = -1;
    for (let i = 0; i < s.length; i++) {
        const ch = s[i];
        if (ch === '"') {
            i++;
            while (i < s.length) {
                if (s[i] === '\\') {
                    i += 2;
                    continue;
                }
                if (s[i] === '"') break;
                i++;
            }
            continue;
        }
        if (ch === "'") {
            const end = matchCharLiteralEnd(s, i);
            if (end > i) {
                i = end;
                continue;
            }
        }
        if (ch === '<') {
            depth++;
        } else if (ch === '>' && (i === 0 || s[i - 1] !== '-')) {
            depth--;
            if (depth === 0) {
                return { closeIdx: i, topAsIdx };
            }
        } else if (depth === 1 && topAsIdx < 0 && s.startsWith(' as ', i)) {
            topAsIdx = i;
        }
    }
    return null;
}

function firstCrateFromTypeExpr(expr, depth = 0) {
    if (depth > 8) return null;
    const cleaned = expr.trim().replace(TYPE_PREFIX_RE, '').trim();
    if (cleaned.startsWith('<')) {
        return extractCrateFromAngle(cleaned, depth + 1);
    }
    const match = cleaned.match(/^([A-Za-z_][A-Za-z0-9_]*)::/);
    return match ? match[1] : null;
}

function extractCrateFromAngle(s, depth = 0) {
    if (depth > 8) return null;
    const matched = findMatchingAngle(s);
    if (!matched || matched.closeIdx <= 1) return null;
    const { closeIdx, topAsIdx } = matched;
    if (topAsIdx > 1) {
        const lhs = firstCrateFromTypeExpr(s.slice(1, topAsIdx), depth);
        if (lhs) return lhs;
        const rhs = firstCrateFromTypeExpr(s.slice(topAsIdx + 4, closeIdx), depth);
        if (rhs) return rhs;
        return null;
    }
    return firstCrateFromTypeExpr(s.slice(1, closeIdx), depth);
}

export function extractCrateName(symbol) {
    if (!symbol || symbol === '<unnamed>') return '<unnamed>';
    const name = demangleRustSymbol(symbol);

    if (name.startsWith('<')) {
        const fromAngle = extractCrateFromAngle(name, 0);
        if (fromAngle) return fromAngle;
    }

    const pathMatch = name.match(/^([A-Za-z_][A-Za-z0-9_]*)::/);
    if (pathMatch) return pathMatch[1];
    if (name.startsWith('__wbindgen_') || name.startsWith('__wbg_') || name.startsWith('wasm_bindgen')) {
        return 'wasm_bindgen';
    }
    if (
        name.startsWith('__')
        || name === 'memcpy' || name === 'memset' || name === 'memmove'
        || name === 'memcmp' || name === 'rust_eh_personality'
    ) {
        return '<runtime>';
    }
    return '<extern>';
}

export function parseWasm(bytes) {
    validateHeader(bytes);
    const sections = [];
    let importedFuncCount = 0;
    let codeBodies = [];
    let funcNames = new Map();
    let hasNameSection = false;
    let dataBytes = 0;
    let codeBytes = 0;

    let pos = 8;
    while (pos < bytes.length) {
        const sectionStart = pos;
        const id = bytes[pos++];
        const { value: payloadBytes, nextOffset: payloadStart } = readVarUint32(bytes, pos, bytes.length);
        const payloadEnd = payloadStart + payloadBytes;
        if (payloadEnd > bytes.length) {
            throw new Error(`Truncated WebAssembly section ${id} at offset ${sectionStart}`);
        }
        const totalBytes = payloadEnd - sectionStart;
        let customName = null;

        if (id === 0) {
            const nameLen = readVarUint32(bytes, payloadStart, payloadEnd);
            const nameEnd = nameLen.nextOffset + nameLen.value;
            if (nameEnd > payloadEnd) {
                throw new Error(`Truncated WebAssembly custom section name at offset ${payloadStart}`);
            }
            customName = utf8Decoder.decode(bytes.subarray(nameLen.nextOffset, nameEnd));
            if (customName === 'name') {
                hasNameSection = true;
                funcNames = parseNameSection(bytes, nameEnd, payloadEnd);
            }
        } else if (id === 2) {
            importedFuncCount = parseImportSection(bytes, payloadStart, payloadEnd);
        } else if (id === 10) {
            codeBytes += totalBytes;
            codeBodies = parseCodeSection(bytes, payloadStart, payloadEnd);
        } else if (id === 11) {
            dataBytes += totalBytes;
        }

        sections.push({
            id,
            name: customName !== null ? `custom:${customName}` : (SECTION_NAMES[id] ?? `section_${id}`),
            customName,
            offset: sectionStart,
            headerBytes: payloadStart - sectionStart,
            payloadBytes,
            totalBytes,
        });
        pos = payloadEnd;
    }

    const functions = codeBodies.map((body) => {
        const index = importedFuncCount + body.localIndex;
        const rawName = funcNames.get(index) ?? null;
        const name = rawName ? demangleRustSymbol(rawName) : `<unnamed#${index}>`;
        return {
            index,
            bodyOffset: body.bodyOffset,
            bodySize: body.bodySize,
            totalSize: body.totalSize,
            rawName,
            name,
            crate: rawName ? extractCrateName(name) : '<unnamed>',
        };
    });

    return { byteLength: bytes.length, sections, importedFuncCount, functions, dataBytes, codeBytes, hasNameSection };
}

export function stripNameSection(bytes) {
    validateHeader(bytes);
    const chunks = [bytes.subarray(0, 8)];
    let pos = 8;
    let totalLen = 8;
    while (pos < bytes.length) {
        const sectionStart = pos;
        const id = bytes[pos++];
        const { value: payloadBytes, nextOffset: payloadStart } = readVarUint32(bytes, pos, bytes.length);
        const payloadEnd = payloadStart + payloadBytes;
        if (payloadEnd > bytes.length) {
            throw new Error(`Truncated WebAssembly section ${id} at offset ${sectionStart}`);
        }
        let drop = false;
        if (id === 0) {
            const nameLen = readVarUint32(bytes, payloadStart, payloadEnd);
            const nameEnd = nameLen.nextOffset + nameLen.value;
            if (nameEnd > payloadEnd) {
                throw new Error(`Truncated WebAssembly custom section name at offset ${payloadStart}`);
            }
            if (utf8Decoder.decode(bytes.subarray(nameLen.nextOffset, nameEnd)) === 'name') drop = true;
        }
        if (!drop) {
            const slice = bytes.subarray(sectionStart, payloadEnd);
            chunks.push(slice);
            totalLen += slice.length;
        }
        pos = payloadEnd;
    }
    const out = new Uint8Array(totalLen);
    let writePos = 0;
    for (const chunk of chunks) {
        out.set(chunk, writePos);
        writePos += chunk.length;
    }
    return out;
}

export function measureBrotliSize(bytes, quality = 11) {
    try {
        return brotliCompressSync(bytes, {
            params: { [zlibConstants.BROTLI_PARAM_QUALITY]: quality },
        }).length;
    } catch {
        return null;
    }
}

export function measureGzipSize(bytes, level = 9) {
    return gzipSync(bytes, { level }).length;
}

export function measureTransferSize(bytes, metric = null, brotliQuality = 11) {
    const raw = bytes.length;
    if (metric === 'gzip') {
        return { metric: 'gzip', compressed: measureGzipSize(bytes), raw };
    }
    if (metric === 'brotli') {
        const compressed = measureBrotliSize(bytes, brotliQuality);
        return compressed === null ? null : { metric: 'brotli', compressed, raw };
    }
    if (metric !== null) {
        throw new Error(`invalid --metric: ${metric} (expected brotli or gzip)`);
    }
    const compressed = measureBrotliSize(bytes, brotliQuality);
    if (compressed !== null) {
        return { metric: 'brotli', compressed, raw };
    }
    return { metric: 'gzip', compressed: measureGzipSize(bytes), raw };
}

function validateSafeFilename(name) {
    if (
        typeof name !== 'string'
        || !name
        || name.includes('/')
        || name.includes('\\')
        || name === '.'
        || name === '..'
        || name.includes('..')
    ) {
        throw new Error(`Unsafe filename in split manifest: ${String(name)}`);
    }
    return name;
}

function measureChunkEntry(entry, manifestDir, brotliQuality = 11) {
    const file = validateSafeFilename(entry.file);
    const fullPath = join(manifestDir, file);
    let raw = typeof entry.raw_bytes === 'number' ? entry.raw_bytes : 0;
    let gzip = null;
    let brotli = typeof entry.brotli_bytes === 'number' ? entry.brotli_bytes : null;
    if (existsSync(fullPath)) {
        const bytes = new Uint8Array(readFileSync(fullPath));
        raw = bytes.length;
        gzip = gzipSync(bytes, { level: 9 }).length;
        const measuredBrotli = measureBrotliSize(bytes, brotliQuality);
        if (measuredBrotli !== null) brotli = measuredBrotli;
    }
    return {
        name: String(entry.name ?? file),
        file,
        hash: typeof entry.hash === 'string' ? entry.hash : null,
        imports: Array.isArray(entry.imports) ? entry.imports.map(String) : [],
        split_points: Array.isArray(entry.split_points) ? entry.split_points.map(String) : [],
        sizes: { raw, gzip, brotli },
    };
}

export function analyzeSplitManifest(manifestPath, mainReport, options = {}) {
    const brotliQuality = options.brotliQuality ?? 11;
    const rawText = readFileSync(manifestPath, 'utf8');
    const manifest = JSON.parse(rawText);
    if (!manifest || typeof manifest !== 'object' || Array.isArray(manifest)) {
        throw new Error(`Invalid split manifest in ${manifestPath}: root must be an object`);
    }
    if (!Array.isArray(manifest.chunks)) {
        throw new Error(`Invalid split manifest in ${manifestPath}: missing chunks array`);
    }
    const manifestDir = dirname(manifestPath);
    const mainFile = typeof manifest.main?.file === 'string'
        ? validateSafeFilename(manifest.main.file)
        : basename(mainReport.file);
    const mainEntry = {
        name: 'main',
        file: mainFile,
        hash: typeof manifest.main?.hash === 'string' ? manifest.main.hash : null,
        sizes: {
            raw: mainReport.sizes.raw,
            gzip: mainReport.sizes.gzip,
            brotli: mainReport.sizes.brotli ?? (typeof manifest.main?.brotli_bytes === 'number' ? manifest.main.brotli_bytes : null),
        },
    };
    const sharedEntry = manifest.shared && typeof manifest.shared === 'object'
        ? measureChunkEntry({ ...manifest.shared, name: manifest.shared.name ?? 'shared' }, manifestDir, brotliQuality)
        : null;
    const chunks = manifest.chunks.map((entry) => measureChunkEntry(entry, manifestDir, brotliQuality));
    const allModules = [mainEntry, ...(sharedEntry ? [sharedEntry] : []), ...chunks];
    const totalRaw = allModules.reduce((acc, m) => acc + m.sizes.raw, 0);
    const totalGzip = allModules.every((m) => m.sizes.gzip !== null)
        ? allModules.reduce((acc, m) => acc + m.sizes.gzip, 0)
        : null;
    const totalBrotli = allModules.every((m) => m.sizes.brotli !== null)
        ? allModules.reduce((acc, m) => acc + m.sizes.brotli, 0)
        : null;
    return {
        build_id: typeof manifest.build_id === 'string' ? manifest.build_id : null,
        manifest: manifestPath,
        main: mainEntry,
        shared: sharedEntry,
        chunks,
        totals: {
            module_count: allModules.length,
            raw: totalRaw,
            gzip: totalGzip,
            brotli: totalBrotli,
        },
    };
}

const PANIC_SYMBOL_PREFIXES = [
    'core::panicking::',
    'core::panic::',
    'std::panicking::',
    'std::panic::',
    'std::sys::backtrace::',
    'std::backtrace::',
    'panic_abort::',
    'panic_unwind::',
    'core::option::expect_failed',
    'core::result::unwrap_failed',
    'core::slice::index::slice_index_',
    'core::slice::index::slice_start_index_',
    'core::slice::index::slice_end_index_',
    'core::cell::panic_already_',
    'alloc::raw_vec::handle_error',
    'alloc::alloc::handle_alloc_error',
    'rust_begin_unwind',
    'rust_panic',
    '__rust_start_panic',
    '__rust_panic_cleanup',
];
const PANIC_SYMBOL_SUBSTRINGS = [
    '::panic_hook::',
    '::panic_fmt',
    '::panic_display',
    '::panic_bounds_check',
    '::panic_const::',
];
const DEBUG_FMT_SUBSTRINGS = [
    ' as core::fmt::Debug>::',
    ' as std::fmt::Debug>::',
    'core::fmt::builders::Debug',
    'core::fmt::Formatter::debug_',
];
const FMT_SYMBOL_PREFIXES = ['core::fmt::', 'alloc::fmt::', 'std::fmt::'];
const FMT_SYMBOL_SUBSTRINGS = [
    ' as core::fmt::',
    ' as std::fmt::',
    ' as alloc::fmt::',
    '<core::fmt::',
    '<alloc::fmt::',
    '<std::fmt::',
];
const SOURCE_PATH_ROOT_PREFIXES = [
    '/rustc/', '/cargo/', '/rune/', '/home/',
    'crates/', 'examples/', 'tools/', 'library/',
];

/**
 * Classifies a demangled Rust symbol into shallow panic/formatting buckets.
 * Returns `'panic'`, `'debug_fmt'` (a subset of `fmt`), `'fmt'`, or `null`.
 */
export function classifyPanicFmtSymbol(name) {
    if (!name || name === '<unnamed>') return null;
    for (const p of PANIC_SYMBOL_PREFIXES) {
        if (name.startsWith(p)) return 'panic';
    }
    for (const s of PANIC_SYMBOL_SUBSTRINGS) {
        if (name.includes(s)) return 'panic';
    }
    for (const s of DEBUG_FMT_SUBSTRINGS) {
        if (name.includes(s)) return 'debug_fmt';
    }
    for (const p of FMT_SYMBOL_PREFIXES) {
        if (name.startsWith(p)) return 'fmt';
    }
    for (const s of FMT_SYMBOL_SUBSTRINGS) {
        if (name.includes(s)) return 'fmt';
    }
    return null;
}

function isPathByte(b) {
    return (b >= 65 && b <= 90)
        || (b >= 97 && b <= 122)
        || (b >= 48 && b <= 57)
        || b === 95 || b === 45 || b === 46 || b === 47 || b === 92 || b === 43;
}

function isFileStemByte(b) {
    return (b >= 65 && b <= 90)
        || (b >= 97 && b <= 122)
        || (b >= 48 && b <= 57)
        || b === 95 || b === 45;
}

function isRuneSourcePath(norm) {
    return norm.startsWith('crates/rune')
        || norm.includes('/crates/rune')
        || norm.startsWith('/rune/')
        || norm.startsWith('rune/')
        || norm.startsWith('rune-');
}

/**
 * Scans raw WebAssembly data-section payload slices for embedded `.rs` source paths.
 * Runs in linear time and handles packed, non-NUL-terminated Rust `&'static str` literals.
 */
export function scanSourcePaths(dataPayloads, dataBytes = 0) {
    let count = 0;
    let totalBytes = 0;
    let runeCount = 0;
    let runeBytes = 0;
    const unique = new Set();

    for (const chunk of dataPayloads) {
        let prevEnd = 0;
        const limit = chunk.length - 3;
        for (let i = 0; i <= limit; i++) {
            if (chunk[i] !== 0x2e || chunk[i + 1] !== 0x72 || chunk[i + 2] !== 0x73) continue;
            if (i <= prevEnd || !isFileStemByte(chunk[i - 1])) continue;
            let start = i;
            let hasSep = false;
            while (start > prevEnd && (i - start) < 256 && isPathByte(chunk[start - 1])) {
                start--;
                const b = chunk[start];
                if (b === 47 || b === 92) hasSep = true;
            }
            if (!hasSep) continue;
            const end = i + 3;
            let cand = utf8Decoder.decode(chunk.subarray(start, end));
            let norm = cand.includes('\\') ? cand.replaceAll('\\', '/') : cand;
            if (
                !norm.startsWith('/')
                && !norm.startsWith('./')
                && !norm.startsWith('../')
                && !SOURCE_PATH_ROOT_PREFIXES.some((p) => norm.startsWith(p))
            ) {
                const firstSlash = norm.indexOf('/');
                let trimAt = -1;
                for (const prefix of SOURCE_PATH_ROOT_PREFIXES) {
                    const idx = norm.indexOf(prefix);
                    if (idx > 0 && idx <= firstSlash && (trimAt < 0 || idx < trimAt)) {
                        trimAt = idx;
                    }
                }
                if (trimAt > 0) {
                    cand = cand.slice(trimAt);
                    norm = norm.slice(trimAt);
                }
            }
            count++;
            totalBytes += cand.length;
            unique.add(cand);
            if (isRuneSourcePath(norm)) {
                runeCount++;
                runeBytes += cand.length;
            }
            prevEnd = end;
            i = end - 1;
        }
    }

    return {
        count,
        unique_count: unique.size,
        bytes: totalBytes,
        rune_count: runeCount,
        rune_bytes: runeBytes,
        share: dataBytes > 0 ? totalBytes / dataBytes : 0,
    };
}

export function analyzeWasm(shippedBytes, namedBytes = shippedBytes, options = {}) {
    const topCratesLimit = options.topCrates ?? 20;
    const topFuncsLimit = options.topFuncs ?? 15;
    const shipped = parseWasm(shippedBytes);
    const named = namedBytes === shippedBytes ? shipped : parseWasm(namedBytes);

    const gzipBytes = gzipSync(shippedBytes, { level: 9 }).length;
    const brotliBytes = measureBrotliSize(shippedBytes, options.brotliQuality ?? 11);

    const sectionMap = new Map();
    for (const sec of shipped.sections) {
        const prev = sectionMap.get(sec.name);
        if (prev) prev.bytes += sec.totalBytes;
        else sectionMap.set(sec.name, { id: sec.id, name: sec.name, bytes: sec.totalBytes });
    }
    const sections = [...sectionMap.values()]
        .sort((a, b) => b.bytes - a.bytes)
        .map((s) => ({ ...s, share: shipped.byteLength > 0 ? s.bytes / shipped.byteLength : 0 }));

    const crateMap = new Map();
    let totalFuncCodeBytes = 0;
    let namedFuncCount = 0;
    let panicBytes = 0, panicFuncs = 0;
    let fmtBytes = 0, fmtFuncs = 0;
    let debugFmtBytes = 0, debugFmtFuncs = 0;
    for (const fn of named.functions) {
        totalFuncCodeBytes += fn.totalSize;
        if (fn.rawName !== null) {
            namedFuncCount++;
            const bucket = classifyPanicFmtSymbol(fn.name);
            if (bucket === 'panic') {
                panicBytes += fn.totalSize;
                panicFuncs++;
            } else if (bucket === 'debug_fmt') {
                debugFmtBytes += fn.totalSize;
                debugFmtFuncs++;
                fmtBytes += fn.totalSize;
                fmtFuncs++;
            } else if (bucket === 'fmt') {
                fmtBytes += fn.totalSize;
                fmtFuncs++;
            }
        }
        const prev = crateMap.get(fn.crate);
        if (prev) { prev.bytes += fn.totalSize; prev.functions += 1; }
        else crateMap.set(fn.crate, { crate: fn.crate, bytes: fn.totalSize, functions: 1 });
    }

    const fnShare = (b) => (totalFuncCodeBytes > 0 ? b / totalFuncCodeBytes : 0);
    const panicFmt = {
        panic: { bytes: panicBytes, functions: panicFuncs, share: fnShare(panicBytes) },
        fmt: { bytes: fmtBytes, functions: fmtFuncs, share: fnShare(fmtBytes) },
        debug_fmt: { bytes: debugFmtBytes, functions: debugFmtFuncs, share: fnShare(debugFmtBytes) },
        total: {
            bytes: panicBytes + fmtBytes,
            functions: panicFuncs + fmtFuncs,
            share: fnShare(panicBytes + fmtBytes),
        },
    };
    const dataPayloads = shipped.sections
        .filter((s) => s.id === 11)
        .map((s) => shippedBytes.subarray(s.offset + s.headerBytes, s.offset + s.totalBytes));
    const sourcePaths = scanSourcePaths(dataPayloads, shipped.dataBytes);

    const allCrates = [...crateMap.values()]
        .sort((a, b) => b.bytes - a.bytes || a.crate.localeCompare(b.crate))
        .map((c) => ({ ...c, share: fnShare(c.bytes) }));

    const topFunctions = [...named.functions]
        .sort((a, b) => b.totalSize - a.totalSize || a.index - b.index)
        .slice(0, topFuncsLimit)
        .map((fn) => ({
            index: fn.index, name: fn.name, crate: fn.crate, bytes: fn.totalSize,
            share: fnShare(fn.totalSize),
        }));

    const textFullCrates = allCrates.filter((c) => TEXT_FULL_CRATE_SET.has(c.crate));
    const textFullBytes = textFullCrates.reduce((acc, c) => acc + c.bytes, 0);
    const textFullFunctions = textFullCrates.reduce((acc, c) => acc + c.functions, 0);
    const textFull = named.hasNameSection
        ? {
            bytes: textFullBytes,
            share: totalFuncCodeBytes > 0 ? textFullBytes / totalFuncCodeBytes : 0,
            functions: textFullFunctions,
            crates: textFullCrates,
        }
        : null;

    return {
        file: options.file ?? 'app_bg.wasm',
        sizes: { raw: shipped.byteLength, gzip: gzipBytes, brotli: brotliBytes },
        data_bytes: shipped.dataBytes,
        code_bytes: shipped.codeBytes,
        function_code_bytes: totalFuncCodeBytes,
        function_count: named.functions.length,
        imported_function_count: named.importedFuncCount,
        named_function_count: namedFuncCount,
        has_name_section: named.hasNameSection,
        panic_fmt: panicFmt,
        source_paths: sourcePaths,
        sections,
        crates: allCrates.slice(0, topCratesLimit),
        all_crates: allCrates,
        total_crates: allCrates.length,
        other_crates_bytes: allCrates.slice(topCratesLimit).reduce((acc, c) => acc + c.bytes, 0),
        other_crates_functions: allCrates.slice(topCratesLimit).reduce((acc, c) => acc + c.functions, 0),
        text_full: textFull,
        top_functions: topFunctions,
    };
}

const fmtInt = (n) => n.toLocaleString('en-US');
const fmtPct = (share) => `${(share * 100).toFixed(1)}%`;

export function formatTextReport(report, options = {}) {
    const lines = [];
    const brotliPart = report.sizes.brotli !== null ? `${fmtInt(report.sizes.brotli)} bytes brotli` : 'brotli n/a';
    const dataShare = report.sizes.raw > 0 ? report.data_bytes / report.sizes.raw : 0;
    const codeShare = report.sizes.raw > 0 ? report.code_bytes / report.sizes.raw : 0;
    lines.push(`=== Wasm Size Report: ${report.file} ===`);
    lines.push(`Total:  ${fmtInt(report.sizes.raw)} bytes raw | ${fmtInt(report.sizes.gzip)} bytes gzip | ${brotliPart}`);
    lines.push(`Data:   ${fmtInt(report.data_bytes)} bytes (${fmtPct(dataShare)} of raw)`);
    lines.push(`Code:   ${fmtInt(report.code_bytes)} bytes (${fmtPct(codeShare)} of raw, ${fmtInt(report.function_count)} functions)`);
    if (report.panic_fmt && report.has_name_section) {
        const pf = report.panic_fmt;
        lines.push(
            `Panic/fmt: ${fmtInt(pf.total.bytes)} bytes (${fmtPct(pf.total.share)} of fn code, shallow; `
            + `panic ${fmtInt(pf.panic.bytes)} B, fmt ${fmtInt(pf.fmt.bytes)} B incl. Debug ${fmtInt(pf.debug_fmt.bytes)} B)`,
        );
    }
    if (report.source_paths) {
        const sp = report.source_paths;
        lines.push(
            `Paths:  ${fmtInt(sp.bytes)} bytes in ${fmtInt(sp.count)} .rs paths `
            + `(${fmtPct(sp.share)} of data; ${fmtInt(sp.rune_count)} Rune, ${fmtInt(sp.rune_bytes)} B)`,
        );
    }

    if (report.split) {
        const buildTag = report.split.build_id ? ` (build ${report.split.build_id})` : '';
        const rows = [
            report.split.main,
            ...(report.split.shared ? [report.split.shared] : []),
            ...report.split.chunks,
        ];
        const nameWidth = Math.max(18, ...rows.map((r) => r.name.length));
        const fileWidth = Math.max(24, ...rows.map((r) => r.file.length));
        lines.push(
            '',
            `Split chunks${buildTag}:`,
            `  ${'Chunk'.padEnd(nameWidth)} ${'File'.padEnd(fileWidth)} ${'Raw'.padStart(12)} ${'Brotli'.padStart(12)}`,
        );
        for (const r of rows) {
            const brStr = r.sizes.brotli !== null ? fmtInt(r.sizes.brotli) : 'n/a';
            lines.push(`  ${r.name.padEnd(nameWidth)} ${r.file.padEnd(fileWidth)} ${fmtInt(r.sizes.raw).padStart(12)} ${brStr.padStart(12)}`);
        }
        const totalLabel = `total (${report.split.totals.module_count} modules)`;
        const totalBr = report.split.totals.brotli !== null ? fmtInt(report.split.totals.brotli) : 'n/a';
        lines.push(`  ${totalLabel.padEnd(nameWidth)} ${''.padEnd(fileWidth)} ${fmtInt(report.split.totals.raw).padStart(12)} ${totalBr.padStart(12)}`);
    }

    if (report.sections.length > 0) {
        lines.push('', 'Sections:', `  ${'Section'.padEnd(22)} ${'Bytes'.padStart(12)} ${'Share'.padStart(7)}`);
        for (const sec of report.sections) {
            lines.push(`  ${sec.name.padEnd(22)} ${fmtInt(sec.bytes).padStart(12)} ${fmtPct(sec.share).padStart(7)}`);
        }
    }

    if (report.crates.length > 0) {
        lines.push('', 'Top crates (by code bytes):', `  ${'Crate'.padEnd(28)} ${'Bytes'.padStart(12)} ${'Share'.padStart(7)} ${'Funcs'.padStart(7)}`);
        for (const c of report.crates) {
            lines.push(`  ${c.crate.padEnd(28)} ${fmtInt(c.bytes).padStart(12)} ${fmtPct(c.share).padStart(7)} ${fmtInt(c.functions).padStart(7)}`);
        }
        const remaining = report.total_crates - report.crates.length;
        if (remaining > 0) {
            const otherShare = report.function_code_bytes > 0 ? report.other_crates_bytes / report.function_code_bytes : 0;
            lines.push(`  ${`(${remaining} other crates)`.padEnd(28)} ${fmtInt(report.other_crates_bytes).padStart(12)} ${fmtPct(otherShare).padStart(7)} ${fmtInt(report.other_crates_functions).padStart(7)}`);
        }
        if (report.has_name_section && report.text_full) {
            const tf = report.text_full;
            const detail = tf.crates.length > 0
                ? `; ${tf.crates.map((c) => `${c.crate} ${fmtInt(c.bytes)}`).join(', ')}`
                : '';
            lines.push(
                `  text-full subtotal: ${fmtInt(tf.bytes)} bytes (${fmtPct(tf.share)} of code, ${fmtInt(tf.functions)} functions${detail})`,
            );
        }
        if (!report.has_name_section && report.function_count > 0) {
            lines.push('  (no wasm name section present; pass --names or inspect an unstripped wasm for crate breakdown)');
        }
    }

    const twiggy = options.twiggy ?? null;
    if (twiggy && (twiggy.top || twiggy.dominators)) {
        if (twiggy.top) lines.push('', 'Twiggy top (shallow size):', twiggy.top.trimEnd());
        if (twiggy.dominators) lines.push('', 'Twiggy dominators (retained size):', twiggy.dominators.trimEnd());
    } else if (report.top_functions.length > 0) {
        lines.push('', 'Top functions (by code bytes):', `  ${'Bytes'.padStart(10)} ${'Share'.padStart(7)}  Function`);
        for (const fn of report.top_functions) {
            lines.push(`  ${fmtInt(fn.bytes).padStart(10)} ${fmtPct(fn.share).padStart(7)}  ${fn.name}`);
        }
    }
    if (report.webgl) {
        lines.push('', formatTextReport(report.webgl, { twiggy: null }));
    }
    return lines.join('\n');
}

function tryRunTwiggy(wasmPath, topN = 15) {
    try {
        const opts = { encoding: 'utf8', stdio: ['ignore', 'pipe', 'ignore'], timeout: 30_000 };
        return {
            top: execFileSync('twiggy', ['top', '-n', String(topN), wasmPath], opts),
            dominators: execFileSync('twiggy', ['dominators', '-n', String(topN), wasmPath], opts),
        };
    } catch {
        return null;
    }
}

function runCli(argv) {
    let stripIn = null, stripOut = null, brotliPath = null, brotliStrip = false;
    let transferMode = false, transferPath = null, transferMetric = null;
    let rawSizeMode = false, rawSizePath = null;
    let wasmPath = null, namedPath = null, manifestPath = null, autoManifest = true;
    let webglWasmPath = null, webglNamedPath = null, webglManifestPath = null;
    let json = false, topN = 20, useTwiggy = true;
    for (let i = 0; i < argv.length; i++) {
        const arg = argv[i];
        if (arg === '--strip-name') { stripIn = argv[++i]; stripOut = argv[++i]; }
        else if (arg === '--brotli-size') {
            if (argv[i + 1] === '--strip') { brotliStrip = true; i++; }
            brotliPath = argv[++i];
        }
        else if (arg === '--transfer-size') {
            transferMode = true;
            while (i + 1 < argv.length) {
                if (argv[i + 1] === '--strip') { brotliStrip = true; i++; }
                else if (argv[i + 1] === '--metric') {
                    if (i + 2 >= argv.length) {
                        console.error('error: --metric requires brotli or gzip');
                        process.exit(2);
                    }
                    transferMetric = argv[i + 2];
                    i += 2;
                }
                else if (argv[i + 1].startsWith('--metric=')) {
                    transferMetric = argv[i + 1].slice('--metric='.length);
                    i++;
                }
                else break;
            }
            if (i + 1 < argv.length && !argv[i + 1].startsWith('--')) {
                transferPath = argv[++i];
            }
        }
        else if (arg === '--raw-size') {
            rawSizeMode = true;
            if (argv[i + 1] === '--strip') { brotliStrip = true; i++; }
            if (i + 1 < argv.length && !argv[i + 1].startsWith('--')) {
                rawSizePath = argv[++i];
            }
        }
        else if (arg === '--metric') {
            if (i + 1 >= argv.length) {
                console.error('error: --metric requires brotli or gzip');
                process.exit(2);
            }
            transferMetric = argv[++i];
        }
        else if (arg.startsWith('--metric=')) transferMetric = arg.slice('--metric='.length);
        else if (arg === '--strip') brotliStrip = true;
        else if (arg === '--wasm') wasmPath = argv[++i];
        else if (arg === '--named') namedPath = argv[++i];
        else if (arg === '--manifest' || arg === '--split-manifest') manifestPath = argv[++i];
        else if (arg === '--webgl-wasm') webglWasmPath = argv[++i];
        else if (arg === '--webgl-named') webglNamedPath = argv[++i];
        else if (arg === '--webgl-manifest') webglManifestPath = argv[++i];
        else if (arg === '--no-manifest') autoManifest = false;
        else if (arg === '--json') json = true;
        else if (arg === '--top') topN = Math.max(1, Number.parseInt(argv[++i], 10) || 20);
        else if (arg === '--no-twiggy') useTwiggy = false;
        else { console.error(`unknown option: ${arg}`); process.exit(2); }
    }

    if (transferMetric !== null && !transferMode) {
        console.error('error: --metric is only supported with --transfer-size');
        process.exit(2);
    }

    if (stripIn && stripOut) {
        writeFileSync(stripOut, stripNameSection(new Uint8Array(readFileSync(stripIn))));
        return;
    }
    if (brotliPath) {
        let bytes = new Uint8Array(readFileSync(brotliPath));
        if (brotliStrip) bytes = stripNameSection(bytes);
        const br = measureBrotliSize(bytes);
        if (br === null) {
            console.error('error: brotli compression is not available in this runtime');
            process.exit(1);
        }
        process.stdout.write(`${br}\n`);
        return;
    }
    if (transferMode) {
        if (transferMetric !== null && transferMetric !== 'brotli' && transferMetric !== 'gzip') {
            console.error(`invalid --metric: ${transferMetric} (expected brotli or gzip)`);
            process.exit(2);
        }
        if (!transferPath) {
            console.error('usage: wasm-size-report.mjs --transfer-size [--strip] [--metric brotli|gzip] FILE');
            process.exit(2);
        }
        let bytes = new Uint8Array(readFileSync(transferPath));
        if (brotliStrip) {
            try {
                bytes = stripNameSection(bytes);
            } catch (err) {
                console.error(`error: ${err.message}`);
                process.exit(1);
            }
        }
        const measured = measureTransferSize(bytes, transferMetric);
        if (measured === null) {
            console.error('error: brotli compression is not available in this runtime');
            process.exit(1);
        }
        process.stdout.write(`${measured.metric} ${measured.compressed} ${measured.raw}\n`);
        return;
    }
    if (rawSizeMode) {
        if (!rawSizePath) {
            console.error('usage: wasm-size-report.mjs --raw-size [--strip] FILE');
            process.exit(2);
        }
        let bytes = new Uint8Array(readFileSync(rawSizePath));
        if (brotliStrip) {
            try {
                bytes = stripNameSection(bytes);
            } catch (err) {
                console.error(`error: ${err.message}`);
                process.exit(1);
            }
        }
        process.stdout.write(`${bytes.length}\n`);
        return;
    }
    if (!wasmPath) {
        console.error('usage: wasm-size-report.mjs --wasm FILE [--named FILE] [--manifest FILE] [--webgl-wasm FILE] [--webgl-manifest FILE] [--json] [--top N]');
        process.exit(2);
    }

    const shippedBytes = new Uint8Array(readFileSync(wasmPath));
    const effectiveNamedPath = namedPath || wasmPath;
    const namedBytes = effectiveNamedPath === wasmPath ? shippedBytes : new Uint8Array(readFileSync(effectiveNamedPath));
    const report = analyzeWasm(shippedBytes, namedBytes, { file: wasmPath, topCrates: topN, topFuncs: Math.min(topN, 15) });
    let effectiveManifest = manifestPath;
    if (!effectiveManifest && autoManifest) {
        const sibling = join(dirname(wasmPath), 'split-manifest.json');
        if (existsSync(sibling)) effectiveManifest = sibling;
    }
    if (effectiveManifest) {
        report.split = analyzeSplitManifest(effectiveManifest, report);
    }
    if (webglWasmPath) {
        const glShipped = new Uint8Array(readFileSync(webglWasmPath));
        const effGlNamed = webglNamedPath || webglWasmPath;
        const glNamed = effGlNamed === webglWasmPath ? glShipped : new Uint8Array(readFileSync(effGlNamed));
        const glReport = analyzeWasm(glShipped, glNamed, { file: webglWasmPath, topCrates: topN, topFuncs: Math.min(topN, 15) });
        let effGlManifest = webglManifestPath;
        if (!effGlManifest && autoManifest) {
            const sibling = join(dirname(webglWasmPath), 'split-manifest-webgl.json');
            if (existsSync(sibling)) effGlManifest = sibling;
        }
        if (effGlManifest) {
            glReport.split = analyzeSplitManifest(effGlManifest, glReport);
        }
        report.webgl = glReport;
    }
    const twiggy = useTwiggy ? tryRunTwiggy(effectiveNamedPath, Math.min(topN, 15)) : null;

    if (json) {
        process.stdout.write(`${JSON.stringify(twiggy ? { ...report, twiggy } : report, null, 2)}\n`);
    } else {
        process.stdout.write(`${formatTextReport(report, { twiggy })}\n`);
    }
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

if (isMain(import.meta.url)) {
    runCli(process.argv.slice(2));
}