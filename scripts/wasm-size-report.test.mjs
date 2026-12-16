import assert from 'node:assert/strict';
import { execFileSync, spawnSync } from 'node:child_process';
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import test from 'node:test';
import { fileURLToPath } from 'node:url';

import {
    analyzeWasm,
    demangleRustSymbol,
    extractCrateName,
    formatTextReport,
    parseWasm,
    readVarUint32,
    stripNameSection,
} from './wasm-size-report.mjs';

const CLI = resolve(fileURLToPath(new URL('./wasm-size-report.mjs', import.meta.url)));
const PY_TESTS = resolve(fileURLToPath(new URL('./wasm_size_report_tests.py', import.meta.url)));

function encodeU32(n) {
    const out = [];
    let v = n >>> 0;
    do {
        let b = v & 0x7f;
        v >>>= 7;
        if (v !== 0) b |= 0x80;
        out.push(b);
    } while (v !== 0);
    return out;
}

function encodeStr(s) {
    const bytes = [...new TextEncoder().encode(s)];
    return [...encodeU32(bytes.length), ...bytes];
}

function encodeSection(id, payload) {
    return [id, ...encodeU32(payload.length), ...payload];
}

function encodeCustomSection(name, body) {
    return encodeSection(0, [...encodeStr(name), ...body]);
}

function encodeNameSection(entries) {
    const subPayload = [...encodeU32(entries.length)];
    for (const [idx, name] of entries) {
        subPayload.push(...encodeU32(idx), ...encodeStr(name));
    }
    const funcSub = [1, ...encodeU32(subPayload.length), ...subPayload];
    return encodeCustomSection('name', funcSub);
}

function buildSyntheticWasm({ includeNameSection = true } = {}) {
    const header = [0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00];

    // Section 2 (import): 2 function imports + 1 memory import + 1 global import.
    const importPayload = [
        ...encodeU32(4),
        ...encodeStr('env'), ...encodeStr('log'), 0x00, ...encodeU32(0),
        ...encodeStr('env'), ...encodeStr('now'), 0x00, ...encodeU32(1),
        ...encodeStr('env'), ...encodeStr('mem'), 0x02, 0x01, ...encodeU32(1), ...encodeU32(16),
        ...encodeStr('env'), ...encodeStr('g'), 0x03, 0x7f, 0x00,
    ];

    // Section 10 (code): 6 defined functions (indices 2..7 because 2 functions were imported).
    const bodies = [
        new Array(200).fill(0x01), // idx 2 -> rune (legacy mangled)
        new Array(120).fill(0x01), // idx 3 -> rune (legacy mangled)
        new Array(150).fill(0x01), // idx 4 -> rune_text (legacy trait impl)
        new Array(90).fill(0x01),  // idx 5 -> rune_text (v0 mangled)
        new Array(60).fill(0x01),  // idx 6 -> wasm_bindgen
        new Array(40).fill(0x01),  // idx 7 -> unnamed
    ];
    const codePayload = [...encodeU32(bodies.length)];
    for (const body of bodies) {
        codePayload.push(...encodeU32(body.length), ...body);
    }

    // Section 11 (data): 128 bytes of data payload.
    const dataPayload = new Array(128).fill(0x41);

    // Custom section "producers" (must survive stripNameSection).
    const producersSec = encodeCustomSection('producers', [0x00]);

    const nameSec = includeNameSection
        ? encodeNameSection([
            [0, 'env::log'],
            [2, '_ZN4rune7runtime5paint4draw17h0123456789abcdefE'],
            [3, '_ZN4rune6layout4flex17hfedcba9876543210E'],
            [4, '_ZN54_$LT$rune_text..Layout$u20$as$u20$core..fmt..Debug$GT$3fmt17h0011223344556677E'],
            [5, '_RNvCs1234_9rune_text5shape6layout'],
            [6, '__wbindgen_malloc'],
        ])
        : [];

    return new Uint8Array([
        ...header,
        ...encodeSection(2, importPayload),
        ...encodeSection(10, codePayload),
        ...encodeSection(11, dataPayload),
        ...producersSec,
        ...nameSec,
    ]);
}

test('parses valid synthetic wasm sections, import offset, and per-crate aggregation', () => {
    const namedWasm = buildSyntheticWasm({ includeNameSection: true });
    const parsed = parseWasm(namedWasm);

    assert.equal(parsed.byteLength, namedWasm.length);
    assert.equal(parsed.importedFuncCount, 2);
    assert.equal(parsed.hasNameSection, true);
    assert.equal(parsed.functions.length, 6);

    const sectionSum = parsed.sections.reduce((acc, s) => acc + s.totalBytes, 0);
    assert.equal(sectionSum + 8, namedWasm.length, 'sections + 8-byte header must equal file size');
    assert.ok(parsed.dataBytes >= 128);
    assert.ok(parsed.codeBytes > 660);

    // Check function index mapping shifted by importedFuncCount (2).
    assert.equal(parsed.functions[0].index, 2);
    assert.equal(parsed.functions[0].name, 'rune::runtime::paint::draw');
    assert.equal(parsed.functions[0].crate, 'rune');

    assert.equal(parsed.functions[2].index, 4);
    assert.equal(parsed.functions[2].name, '<rune_text::Layout as core::fmt::Debug>::fmt');
    assert.equal(parsed.functions[2].crate, 'rune_text');

    assert.equal(parsed.functions[3].index, 5);
    assert.equal(parsed.functions[3].crate, 'rune_text');

    assert.equal(parsed.functions[4].index, 6);
    assert.equal(parsed.functions[4].crate, 'wasm_bindgen');

    assert.equal(parsed.functions[5].index, 7);
    assert.equal(parsed.functions[5].crate, '<unnamed>');

    // Strip the name section and analyze shipped (stripped) + named pair.
    const strippedWasm = stripNameSection(namedWasm);
    assert.ok(strippedWasm.length < namedWasm.length);
    const parsedStripped = parseWasm(strippedWasm);
    assert.equal(parsedStripped.hasNameSection, false);
    assert.ok(
        parsedStripped.sections.some((s) => s.name === 'custom:producers'),
        'non-name custom sections must be preserved',
    );
    assert.deepEqual(stripNameSection(strippedWasm), strippedWasm, 'stripping is idempotent');

    const report = analyzeWasm(strippedWasm, namedWasm, { file: 'out/app_bg.wasm' });
    assert.equal(report.sizes.raw, strippedWasm.length);
    assert.ok(report.sizes.gzip > 0);
    assert.ok(report.sizes.brotli !== null && report.sizes.brotli > 0);
    assert.equal(report.function_count, 6);
    assert.equal(report.imported_function_count, 2);
    assert.equal(report.named_function_count, 5);
    assert.equal(report.has_name_section, true);

    // Crates sorted by aggregated code bytes: rune (200+2 + 120+1 = 323) > rune_text (150+2 + 90+1 = 243) > wasm_bindgen (61) > <unnamed> (41).
    assert.deepEqual(
        report.crates.map((c) => c.crate),
        ['rune', 'rune_text', 'wasm_bindgen', '<unnamed>'],
    );
    assert.equal(report.crates[0].functions, 2);
    assert.equal(report.crates[1].functions, 2);
    assert.ok(report.crates[0].bytes > report.crates[1].bytes);

    const text = formatTextReport(report);
    assert.match(text, /=== Wasm Size Report: out\/app_bg\.wasm ===/);
    assert.match(text, /bytes raw \| .* bytes gzip \| .* bytes brotli/);
    assert.match(text, /Top crates \(by code bytes\):/);
    assert.match(text, /\brune\b/);
    assert.match(text, /\brune_text\b/);
    assert.match(text, /Top functions \(by code bytes\):/);

    const withTwiggy = formatTextReport(report, {
        twiggy: { top: '  100  50%  rune::draw\n', dominators: '  100  50%  rune::draw\n' },
    });
    assert.match(withTwiggy, /Twiggy top \(shallow size\):/);
    assert.match(withTwiggy, /Twiggy dominators \(retained size\):/);
});

test('handles minimal 8-byte valid wasm cleanly', () => {
    const minimal = new Uint8Array([0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00]);
    const parsed = parseWasm(minimal);
    assert.equal(parsed.sections.length, 0);
    assert.equal(parsed.functions.length, 0);
    assert.equal(parsed.dataBytes, 0);
    assert.equal(parsed.codeBytes, 0);
    assert.deepEqual(stripNameSection(minimal), minimal);
    const report = analyzeWasm(minimal);
    assert.equal(report.sizes.raw, 8);
    assert.deepEqual(report.crates, []);
});

test('demangles Rust symbols and extracts crate prefixes accurately', () => {
    assert.equal(
        demangleRustSymbol('_ZN4rune7runtime5paint4draw17h0123456789abcdefE'),
        'rune::runtime::paint::draw',
    );
    assert.equal(extractCrateName('<&mut alloc::string::String as core::fmt::Write>::write_str'), 'alloc');
    assert.equal(extractCrateName('<str as rune_text::Measure>::measure'), 'rune_text');
    assert.equal(extractCrateName('<() as core::default::Default>::default'), 'core');
    assert.equal(extractCrateName('_RNvCs1234_10read_fonts5table4head'), 'read_fonts');
    assert.equal(extractCrateName('__wbg_canvas_1234'), 'wasm_bindgen');
    assert.equal(extractCrateName('memcpy'), '<runtime>');
    assert.equal(extractCrateName('custom_c_entry'), '<extern>');
    assert.equal(extractCrateName(''), '<unnamed>');
});

test('rejects truncated and malformed wasm binaries cleanly', () => {
    assert.throws(() => parseWasm(new Uint8Array([])), /too short/);
    assert.throws(() => parseWasm(new Uint8Array([0x00, 0x61, 0x73])), /too short/);
    assert.throws(() => parseWasm(new Uint8Array([0xde, 0xad, 0xbe, 0xef, 1, 0, 0, 0])), /bad magic/);
    assert.throws(() => parseWasm(new Uint8Array([0x00, 0x61, 0x73, 0x6d, 2, 0, 0, 0])), /unsupported version/);

    // Truncated LEB128 varint (continuation bit set at EOF).
    assert.throws(() => readVarUint32(new Uint8Array([0x80]), 0), /Truncated WebAssembly LEB128/);
    // Overflowing u32 LEB128 (5th byte has high nibble set).
    assert.throws(() => readVarUint32(new Uint8Array([0x80, 0x80, 0x80, 0x80, 0x10]), 0), /u32 overflow/);

    // Section declares 50 bytes but buffer ends early.
    const truncatedSection = new Uint8Array([0x00, 0x61, 0x73, 0x6d, 1, 0, 0, 0, 11, 50, 0x00, 0x00]);
    assert.throws(() => parseWasm(truncatedSection), /Truncated WebAssembly section/);
    assert.throws(() => stripNameSection(truncatedSection), /Truncated WebAssembly section/);

    // Code section declares 1 function of length 99 inside a 4-byte code payload.
    const truncatedCode = new Uint8Array([0x00, 0x61, 0x73, 0x6d, 1, 0, 0, 0, 10, 4, 1, 99, 0x01, 0x0b]);
    assert.throws(() => parseWasm(truncatedCode), /Truncated WebAssembly code body/);

    // Custom "name" section with truncated function-name subsection.
    const badNamePayload = [...encodeStr('name'), 1, 50, 1, 0, 4, 0x61];
    const truncatedName = new Uint8Array([0x00, 0x61, 0x73, 0x6d, 1, 0, 0, 0, ...encodeSection(0, badNamePayload)]);
    assert.throws(() => parseWasm(truncatedName), /Truncated WebAssembly name subsection/);

    // Unknown import kind (0x7f).
    const badImport = new Uint8Array([
        0x00, 0x61, 0x73, 0x6d, 1, 0, 0, 0,
        ...encodeSection(2, [1, ...encodeStr('e'), ...encodeStr('f'), 0x7f]),
    ]);
    assert.throws(() => parseWasm(badImport), /Unknown WebAssembly import kind/);
});

test('CLI supports --strip-name, text output, and --json output', () => {
    const dir = mkdtempSync(join(tmpdir(), 'rune-wasm-report-test-'));
    try {
        const namedPath = join(dir, 'named.wasm');
        const strippedPath = join(dir, 'stripped.wasm');
        writeFileSync(namedPath, buildSyntheticWasm({ includeNameSection: true }));

        execFileSync(process.execPath, [CLI, '--strip-name', namedPath, strippedPath]);
        const strippedBytes = new Uint8Array(readFileSync(strippedPath));
        assert.equal(parseWasm(strippedBytes).hasNameSection, false);

        const jsonOut = execFileSync(
            process.execPath,
            [CLI, '--wasm', strippedPath, '--named', namedPath, '--json', '--no-twiggy'],
            { encoding: 'utf8' },
        );
        const parsed = JSON.parse(jsonOut);
        assert.equal(parsed.sizes.raw, strippedBytes.length);
        assert.equal(parsed.crates[0].crate, 'rune');
        assert.equal(parsed.crates[1].crate, 'rune_text');
        assert.ok(parsed.sizes.brotli > 0);

        const textOut = execFileSync(
            process.execPath,
            [CLI, '--wasm', strippedPath, '--named', namedPath, '--no-twiggy'],
            { encoding: 'utf8' },
        );
        assert.match(textOut, /Top crates \(by code bytes\):/);
        assert.match(textOut, /bytes brotli/);
    } finally {
        rmSync(dir, { recursive: true, force: true });
    }
});

test('Python fallback passes crate aggregation and truncated/malformed import unit tests', (t) => {
    const probe = spawnSync('python3', ['-c', 'import sys; sys.exit(0 if sys.version_info >= (3, 10) else 1)'], {
        encoding: 'utf8',
    });
    if (probe.status !== 0) {
        t.skip('python3 >= 3.10 not available');
        return;
    }
    execFileSync('python3', [PY_TESTS, '-v'], { encoding: 'utf8' });
});

test('analyzes split-manifest.json alongside main in JSON and text reports and supports --brotli-size', async () => {
    const { analyzeSplitManifest, measureBrotliSize } = await import('./wasm-size-report.mjs');
    const dir = mkdtempSync(join(tmpdir(), 'rune-wasm-split-report-'));
    try {
        const mainBytes = stripNameSection(buildSyntheticWasm({ includeNameSection: true }));
        const namedBytes = buildSyntheticWasm({ includeNameSection: true });
        const sharedBytes = new Uint8Array([
            0x00, 0x61, 0x73, 0x6d, 1, 0, 0, 0,
            ...encodeSection(11, new Array(96).fill(0x42)),
        ]);
        const settingsBytes = new Uint8Array([
            0x00, 0x61, 0x73, 0x6d, 1, 0, 0, 0,
            ...encodeSection(11, new Array(240).fill(0x55)),
        ]);

        const mainPath = join(dir, 'app_bg.wasm');
        const namedPath = join(dir, 'named.wasm');
        const sharedFile = 'shared.112233445566.wasm';
        const settingsFile = 'settings.aabbccddeeff.wasm';
        const manifestPath = join(dir, 'split-manifest.json');

        writeFileSync(mainPath, mainBytes);
        writeFileSync(namedPath, namedBytes);
        writeFileSync(join(dir, sharedFile), sharedBytes);
        writeFileSync(join(dir, settingsFile), settingsBytes);
        writeFileSync(
            manifestPath,
            JSON.stringify({
                build_id: '0123456789abcdef',
                main: {
                    file: 'app_bg.wasm',
                    hash: '0'.repeat(64),
                    raw_bytes: mainBytes.length,
                    brotli_bytes: null,
                },
                shared: {
                    name: 'shared',
                    file: sharedFile,
                    hash: '1'.repeat(64),
                    raw_bytes: sharedBytes.length,
                    brotli_bytes: null,
                    imports: ['main'],
                    split_points: [],
                },
                chunks: [
                    {
                        name: 'settings',
                        file: settingsFile,
                        hash: '2'.repeat(64),
                        raw_bytes: settingsBytes.length,
                        brotli_bytes: null,
                        imports: ['main', 'shared'],
                        split_points: ['rune_split_settings'],
                    },
                ],
            }, null, 2),
        );

        // --brotli-size (raw and --strip) matches measureBrotliSize
        const brRaw = Number.parseInt(
            execFileSync(process.execPath, [CLI, '--brotli-size', mainPath], { encoding: 'utf8' }).trim(),
            10,
        );
        assert.equal(brRaw, measureBrotliSize(mainBytes));
        const brStripped = Number.parseInt(
            execFileSync(process.execPath, [CLI, '--brotli-size', '--strip', namedPath], { encoding: 'utf8' }).trim(),
            10,
        );
        assert.equal(brStripped, brRaw);

        // Auto-detects sibling split-manifest.json for JSON output
        const jsonOut = execFileSync(
            process.execPath,
            [CLI, '--wasm', mainPath, '--named', namedPath, '--json', '--no-twiggy'],
            { encoding: 'utf8' },
        );
        const parsed = JSON.parse(jsonOut);
        assert.equal(parsed.split.build_id, '0123456789abcdef');
        assert.equal(parsed.split.main.file, 'app_bg.wasm');
        assert.equal(parsed.split.main.sizes.raw, mainBytes.length);
        assert.equal(parsed.split.shared.file, sharedFile);
        assert.equal(parsed.split.shared.sizes.raw, sharedBytes.length);
        assert.ok(parsed.split.shared.sizes.brotli > 0);
        assert.equal(parsed.split.chunks.length, 1);
        assert.equal(parsed.split.chunks[0].name, 'settings');
        assert.equal(parsed.split.chunks[0].file, settingsFile);
        assert.equal(parsed.split.chunks[0].sizes.raw, settingsBytes.length);
        assert.ok(parsed.split.chunks[0].sizes.brotli > 0);
        assert.equal(parsed.split.totals.module_count, 3);
        assert.equal(parsed.split.totals.raw, mainBytes.length + sharedBytes.length + settingsBytes.length);
        assert.equal(
            parsed.split.totals.brotli,
            parsed.split.main.sizes.brotli + parsed.split.shared.sizes.brotli + parsed.split.chunks[0].sizes.brotli,
        );

        // Text output prints per-chunk table with raw + brotli columns
        const textOut = execFileSync(
            process.execPath,
            [CLI, '--wasm', mainPath, '--named', namedPath, '--no-twiggy'],
            { encoding: 'utf8' },
        );
        assert.match(textOut, /Split chunks \(build 0123456789abcdef\):/);
        assert.match(textOut, /shared\.112233445566\.wasm/);
        assert.match(textOut, /settings\.aabbccddeeff\.wasm/);
        assert.match(textOut, /total \(3 modules\)/);

        // --no-manifest skips sibling split-manifest.json cleanly
        const noManifestJson = JSON.parse(
            execFileSync(
                process.execPath,
                [CLI, '--wasm', mainPath, '--named', namedPath, '--no-manifest', '--json', '--no-twiggy'],
                { encoding: 'utf8' },
            ),
        );
        assert.equal('split' in noManifestJson, false);

        // Rejects path traversal filenames in manifest
        const badManifest = join(dir, 'bad-manifest.json');
        writeFileSync(badManifest, JSON.stringify({
            build_id: '0123456789abcdef',
            main: { file: 'app_bg.wasm' },
            chunks: [{ name: 'evil', file: '../evil.wasm' }],
        }));
        assert.throws(() => analyzeSplitManifest(badManifest, parsed), /Unsafe filename/);
    } finally {
        rmSync(dir, { recursive: true, force: true });
    }
});

test('supports --webgl-wasm and --webgl-manifest with top-level webgl key while preserving WebGPU fields (#8006)', () => {
    const dir = mkdtempSync(join(tmpdir(), 'rune-wasm-dual-report-'));
    try {
        const gpuMain = stripNameSection(buildSyntheticWasm({ includeNameSection: true }));
        const gpuChunk = stripNameSection(buildSyntheticWasm({ includeNameSection: false }));
        const glMain = buildSyntheticWasm({ includeNameSection: true });
        const glChunk = stripNameSection(buildSyntheticWasm({ includeNameSection: false }));

        const gpuMainPath = join(dir, 'app_bg.wasm');
        const glMainPath = join(dir, 'app-webgl_bg.wasm');
        writeFileSync(gpuMainPath, gpuMain);
        writeFileSync(glMainPath, glMain);
        writeFileSync(join(dir, 'settings.111111111111.wasm'), gpuChunk);
        writeFileSync(join(dir, 'settings.webgl.222222222222.wasm'), glChunk);

        const gpuManPath = join(dir, 'split-manifest.json');
        const glManPath = join(dir, 'split-manifest-webgl.json');
        writeFileSync(gpuManPath, JSON.stringify({
            build_id: '1111222233334444',
            main: { file: 'app_bg.wasm', raw_bytes: gpuMain.length },
            shared: null,
            chunks: [{ name: 'settings', file: 'settings.111111111111.wasm', raw_bytes: gpuChunk.length }],
        }));
        writeFileSync(glManPath, JSON.stringify({
            build_id: '5555666677778888',
            chunk_tag: 'webgl',
            main: { file: 'app-webgl_bg.wasm', raw_bytes: glMain.length },
            shared: null,
            chunks: [{ name: 'settings', file: 'settings.webgl.222222222222.wasm', raw_bytes: glChunk.length }],
        }));

        const jsonOut = JSON.parse(execFileSync(
            process.execPath,
            [CLI, '--wasm', gpuMainPath, '--manifest', gpuManPath, '--webgl-wasm', glMainPath, '--webgl-manifest', glManPath, '--json', '--no-twiggy'],
            { encoding: 'utf8' },
        ));
        assert.equal(jsonOut.sizes.raw, gpuMain.length);
        assert.equal(jsonOut.split.build_id, '1111222233334444');
        assert.equal(jsonOut.split.chunks[0].file, 'settings.111111111111.wasm');
        assert.equal(jsonOut.webgl.sizes.raw, glMain.length);
        assert.equal(jsonOut.webgl.split.build_id, '5555666677778888');
        assert.equal(jsonOut.webgl.split.chunks[0].file, 'settings.webgl.222222222222.wasm');

        const textOut = execFileSync(
            process.execPath,
            [CLI, '--wasm', gpuMainPath, '--manifest', gpuManPath, '--webgl-wasm', glMainPath, '--webgl-manifest', glManPath, '--no-twiggy'],
            { encoding: 'utf8' },
        );
        assert.match(textOut, /settings\.111111111111\.wasm/);
        assert.match(textOut, /settings\.webgl\.222222222222\.wasm/);
    } finally {
        rmSync(dir, { recursive: true, force: true });
    }
});