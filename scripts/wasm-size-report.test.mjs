import assert from 'node:assert/strict';
import { execFileSync, spawnSync } from 'node:child_process';
import { mkdtempSync, readFileSync, rmSync, symlinkSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join, resolve } from 'node:path';
import test from 'node:test';
import { fileURLToPath, pathToFileURL } from 'node:url';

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
    assert.equal(report.text_full.bytes, 243);
    assert.equal(report.text_full.functions, 2);
    assert.deepEqual(report.text_full.crates.map((c) => c.crate), ['rune_text']);
    assert.ok(text.includes('  text-full subtotal: 243 bytes (36.4% of code, 2 functions; rune_text 243)'));
    assert.match(text, /Top functions \(by code bytes\):/);

    // Subtotal aggregates across all crates even when truncated by topCrates.
    const truncated = analyzeWasm(strippedWasm, namedWasm, { topCrates: 1 });
    assert.equal(truncated.crates.length, 1);
    assert.equal(truncated.text_full.bytes, 243);

    // Stripped wasm without a name section reports text_full as null and omits the line.
    const strippedReport = analyzeWasm(strippedWasm);
    assert.equal(strippedReport.text_full, null);
    assert.ok(!formatTextReport(strippedReport).includes('text-full subtotal:'));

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

test('strips variable-length v0 disambiguators and classifies full 17-shape Rust symbol matrix (#8024)', () => {
    const cases = [
        // 16-hex, 15-hex, and 1-hex v0 crate disambiguators
        [
            'rune[a1b2c3d4e5f60718]::runtime::paint::draw',
            'rune::runtime::paint::draw',
            'rune',
        ],
        [
            'rune_render[a1b2c3d4e5f6071]::gpu::submit',
            'rune_render::gpu::submit',
            'rune_render',
        ],
        [
            'rune_kit[f]::button::render',
            'rune_kit::button::render',
            'rune_kit',
        ],
        // <Type<OtherCrate::G>>::method and <Type as OtherCrate::Trait>::method
        [
            '<rune[1234abcd]::Cache<other_crate[9a0b]::Entry>>::get',
            '<rune::Cache<other_crate::Entry>>::get',
            'rune',
        ],
        [
            '<Type<other_crate[9a0b]::G>>::method',
            '<Type<other_crate::G>>::method',
            '<extern>',
        ],
        [
            '<Type as other_crate[5678ef01]::Trait>::method',
            '<Type as other_crate::Trait>::method',
            'other_crate',
        ],
        // <[f32] as rune_math::SimdSlice>::sum preserving [f32] / [f64]
        [
            '<[f32] as rune_math[abc123def456]::SimdSlice>::sum',
            '<[f32] as rune_math::SimdSlice>::sum',
            'rune_math',
        ],
        [
            '<[f64] as rune_math[abc123def456]::SimdSlice>::dot',
            '<[f64] as rune_math::SimdSlice>::dot',
            'rune_math',
        ],
        // Function pointer arrow `->` inside angle-bracketed impl
        [
            '<fn(core[1234567890abcdef]::Fmt) -> core[1234567890abcdef]::Res as rune[fedcba9876543210]::FmtFn>::call',
            '<fn(core::Fmt) -> core::Res as rune::FmtFn>::call',
            'rune',
        ],
        // Higher-ranked trait bound for<'a> and reference/dyn qualifiers
        [
            '<&mut dyn for<\'a> rune[abcdef0123456789]::Widget<\'a>>::paint',
            '<&mut dyn for<\'a> rune::Widget<\'a>>::paint',
            'rune',
        ],
        [
            '<&\'a mut dyn for<\'b, \'c> rune[f]::Widget<\'b>>::paint',
            '<&\'a mut dyn for<\'b, \'c> rune::Widget<\'b>>::paint',
            'rune',
        ],
        // Char-literal and quoted-string const generics without eating lifetimes
        [
            '<Scanner<\'<\'> as rune_svg[12345678]::Parse>::parse',
            '<Scanner<\'<\'> as rune_svg::Parse>::parse',
            'rune_svg',
        ],
        [
            '<Scanner<\'>\'> as rune_svg[12345678]::Parse>::parse',
            '<Scanner<\'>\'> as rune_svg::Parse>::parse',
            'rune_svg',
        ],
        [
            '<Scanner<\'\\\'\'> as rune_svg[12345678]::Parse>::parse',
            '<Scanner<\'\\\'\'> as rune_svg::Parse>::parse',
            'rune_svg',
        ],
        [
            '<Scanner<\'\\\\\'> as rune_svg[12345678]::Parse>::parse',
            '<Scanner<\'\\\\\'> as rune_svg::Parse>::parse',
            'rune_svg',
        ],
        [
            '<ConstStr<"a\\" > as evil::X"> as rune_svg[12345678]::Parse>::parse',
            '<ConstStr<"a\\" > as evil::X"> as rune_svg::Parse>::parse',
            'rune_svg',
        ],
        // Free closure
        [
            'rune[a1b2c3d4e5f60718]::runtime::spawn::{closure#0}',
            'rune::runtime::spawn::{closure#0}',
            'rune',
        ],
        // Nested <<...>> closures/futures
        [
            '<<rune[a1b2c3d4e5f60718]::RuntimeCore>::build::{closure#0} as core[0123456789abcdef]::future::Future>::poll',
            '<<rune::RuntimeCore>::build::{closure#0} as core::future::Future>::poll',
            'rune',
        ],
        [
            '<<str as rune_text[1234567890abcdef]::Measure>::measure::{closure#0} as core[fedcba9876543210]::ops::FnMut<()>>::call_mut',
            '<<str as rune_text::Measure>::measure::{closure#0} as core::ops::FnMut<()>>::call_mut',
            'rune_text',
        ],
        // std / core / alloc
        [
            'std[1122334455667788]::panicking::begin_panic',
            'std::panicking::begin_panic',
            'std',
        ],
        [
            'core[2233445566778899]::fmt::write',
            'core::fmt::write',
            'core',
        ],
        [
            'alloc[33445566778899aa]::raw_vec::finish_grow',
            'alloc::raw_vec::finish_grow',
            'alloc',
        ],
        // dlmalloc[hash]::... vs raw C dlmalloc
        [
            'dlmalloc[0123456789abcdef]::dlmalloc::Dlmalloc::malloc',
            'dlmalloc::dlmalloc::Dlmalloc::malloc',
            'dlmalloc',
        ],
        [
            'dlmalloc',
            'dlmalloc',
            '<extern>',
        ],
        // Runtime, wasm_bindgen, and non-Rust bracketed C symbols
        [
            '__wasm_call_ctors',
            '__wasm_call_ctors',
            '<runtime>',
        ],
        [
            '__wbindgen_malloc',
            '__wbindgen_malloc',
            'wasm_bindgen',
        ],
        [
            'c_sym[deadbeef]',
            'c_sym[deadbeef]',
            '<extern>',
        ],
        // Quoted const-generic literals preserve crate[hex]:: contents verbatim
        [
            'rune[a1b2]::Tag<"crate[abc]::x">::run',
            'rune::Tag<"crate[abc]::x">::run',
            'rune',
        ],
        [
            '<ConstStr<"crate[abc]::x"> as rune_svg[1234]::Parse>::parse',
            '<ConstStr<"crate[abc]::x"> as rune_svg::Parse>::parse',
            'rune_svg',
        ],
        [
            '<Scanner<\'"\'> as rune_svg[1234]::Parse>::parse',
            '<Scanner<\'"\'> as rune_svg::Parse>::parse',
            'rune_svg',
        ],
        // Explicit type-prefix parity: #[splat], *const, *mut, impl, '_
        [
            '<#[splat] rune_math[abc123]::Vec4>::splat',
            '<#[splat] rune_math::Vec4>::splat',
            'rune_math',
        ],
        [
            '<*const rune_gpu[deadbeef]::RawBuf>::addr',
            '<*const rune_gpu::RawBuf>::addr',
            'rune_gpu',
        ],
        [
            '<*mut rune_gpu[deadbeef]::RawBuf>::write',
            '<*mut rune_gpu::RawBuf>::write',
            'rune_gpu',
        ],
        [
            '<impl rune_kit[f]::Theme as core[1234]::clone::Clone>::clone',
            '<impl rune_kit::Theme as core::clone::Clone>::clone',
            'rune_kit',
        ],
        [
            '<&\'_ mut rune_text[1234]::Span<\'_>>::len',
            '<&\'_ mut rune_text::Span<\'_>>::len',
            'rune_text',
        ],
        // Legacy mangled (including generic $u...$ and $SP$ escapes) and already-demangled legacy
        [
            '_ZN4rune7runtime14foo$u7b$0$u7d$17h0123456789abcdefE',
            'rune::runtime::foo{0}',
            'rune',
        ],
        [
            '_ZN4rune7runtime7at$SP$017h0123456789abcdefE',
            'rune::runtime::at@0',
            'rune',
        ],
        [
            'rune::runtime::paint::draw::h0123456789abcdef',
            'rune::runtime::paint::draw',
            'rune',
        ],
        // Raw v0 mangled paths including closure namespace NC0... fallback
        [
            '_RNvC4rune3foo',
            'rune::foo',
            'rune',
        ],
        [
            '_RNvCs1234_10read_fonts5table4head',
            'read_fonts::table',
            'read_fonts',
        ],
        [
            '_RNC0_Cs1234_9rune_text',
            'rune_text::_RNC0_Cs1234_9rune_text',
            'rune_text',
        ],
    ];

    for (const [raw, expectedDemangled, expectedCrate] of cases) {
        assert.equal(demangleRustSymbol(raw), expectedDemangled, `demangle(${raw})`);
        assert.equal(extractCrateName(raw), expectedCrate, `crate(${raw})`);
    }

    // Deeply nested angle brackets respect depth bound without throwing
    const deep = '<<<<<<<<<<rune[a]::X>::a>::b>::c>::d>::e>::f>::g>::h>::i>::j';
    assert.doesNotThrow(() => extractCrateName(deep));
});

test('analyzeWasm attributes v0-demangled wasm functions to real crates and strips disambiguators from top_functions (#8024)', () => {
    const funcs = [
        [300, 'rune[a1b2c3d4e5f60718]::runtime::paint::draw'],
        [220, '<<rune[a1b2c3d4e5f60718]::RuntimeCore>::build::{closure#0} as core[0123456789abcdef]::future::Future>::poll'],
        [180, '<<str as rune_text[1234567890abcdef]::Measure>::measure::{closure#0} as core[fedcba9876543210]::ops::FnMut<()>>::call_mut'],
        [150, '<[f32] as rune_math[abc123def456789]::SimdSlice>::sum'],
        [120, '<fn(core[1234567890abcdef]::Fmt) -> core[1234567890abcdef]::Res as rune[fedcba9876543210]::FmtFn>::call'],
        [100, '<&mut dyn for<\'a> rune_kit[f]::Widget<\'a>>::paint'],
        [90, 'dlmalloc[0123456789abcdef]::dlmalloc::Dlmalloc::malloc'],
        [60, '__wbindgen_malloc'],
        [50, '__wasm_call_ctors'],
        [40, 'dlmalloc'],
    ];

    const codePayload = [...encodeU32(funcs.length)];
    const nameEntries = [];
    funcs.forEach(([size, name], idx) => {
        codePayload.push(...encodeU32(size), ...new Array(size).fill(0x01));
        nameEntries.push([idx, name]);
    });

    const wasmBytes = new Uint8Array([
        0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00,
        ...encodeSection(10, codePayload),
        ...encodeNameSection(nameEntries),
    ]);

    const report = analyzeWasm(wasmBytes, wasmBytes, { file: 'v0_app_bg.wasm' });
    const crateMap = new Map(report.crates.map((c) => [c.crate, c]));

    assert.deepEqual(
        report.crates.map((c) => c.crate),
        ['rune', 'rune_text', 'rune_math', 'rune_kit', 'dlmalloc', 'wasm_bindgen', '<runtime>', '<extern>'],
    );
    assert.equal(crateMap.get('rune').functions, 3);
    assert.equal(crateMap.get('rune_text').functions, 1);
    assert.equal(crateMap.get('rune_math').functions, 1);
    assert.equal(crateMap.get('rune_kit').functions, 1);
    assert.equal(crateMap.get('dlmalloc').functions, 1);
    assert.equal(crateMap.get('<extern>').functions, 1);
    assert.equal(crateMap.get('<extern>').bytes, 41);

    for (const fn of report.top_functions) {
        assert.doesNotMatch(fn.name, /\[[0-9a-f]{1,16}\]::/, `disambiguator leaked in ${fn.name}`);
    }
    assert.ok(
        report.top_functions.some((fn) => fn.name === '<[f32] as rune_math::SimdSlice>::sum'),
        'slice type [f32] must be preserved in top_functions',
    );
});

test('CLI runs --strip-name, --brotli-size, and reports when invoked via symlinked paths (#9717)', () => {
    const dir = mkdtempSync(join(tmpdir(), 'rune-wasm-symlink-cli-'));
    try {
        const namedWasm = buildSyntheticWasm({ includeNameSection: true });
        const namedPath = join(dir, 'named.wasm');
        const dstPath = join(dir, 'app_bg.wasm');
        writeFileSync(namedPath, namedWasm);
        // Mirror web-build.sh: dst already holds the unstripped wasm before --strip-name overwrites it.
        writeFileSync(dstPath, namedWasm);

        const scriptsDirLink = join(dir, 'scripts-link');
        symlinkSync(dirname(CLI), scriptsDirLink, process.platform === 'win32' ? 'junction' : 'dir');
        const cliViaDirLink = join(scriptsDirLink, 'wasm-size-report.mjs');

        // 1. --strip-name via symlinked directory must overwrite dst with a name-stripped binary
        execFileSync(process.execPath, [cliViaDirLink, '--strip-name', namedPath, dstPath], {
            encoding: 'utf8',
        });
        const strippedBytes = new Uint8Array(readFileSync(dstPath));
        const parsedStripped = parseWasm(strippedBytes);
        assert.equal(parsedStripped.hasNameSection, false, 'custom(name) section must be stripped');
        assert.ok(strippedBytes.length < namedWasm.length, 'stripped wasm must be smaller than named wasm');

        // 2. --brotli-size via symlinked directory must print the compressed byte count
        const brotliOut = execFileSync(
            process.execPath,
            [cliViaDirLink, '--brotli-size', dstPath],
            { encoding: 'utf8' },
        ).trim();
        assert.match(brotliOut, /^[1-9]\d*$/, `expected positive integer brotli size, got ${JSON.stringify(brotliOut)}`);

        // 3. --json size report via symlinked directory must emit non-empty JSON report
        const jsonOut = execFileSync(
            process.execPath,
            [cliViaDirLink, '--wasm', dstPath, '--named', namedPath, '--json', '--no-twiggy'],
            { encoding: 'utf8' },
        );
        const parsed = JSON.parse(jsonOut);
        assert.equal(parsed.sizes.raw, strippedBytes.length);
        assert.ok(parsed.crates.some((c) => c.crate === 'rune'));

        // 4. Direct symlink to the script file (including a different filename) must also run CLI
        const cliFileLink = join(dir, 'size-report-alias.mjs');
        let createdFileLink = false;
        try {
            symlinkSync(CLI, cliFileLink);
            createdFileLink = true;
        } catch (err) {
            if (process.platform !== 'win32' || err.code !== 'EPERM') throw err;
        }
        if (createdFileLink) {
            const textOut = execFileSync(
                process.execPath,
                [cliFileLink, '--wasm', dstPath, '--named', namedPath, '--no-twiggy'],
                { encoding: 'utf8' },
            );
            assert.match(textOut, /=== Wasm Size Report:/);
        }

        // 5. Importing the module from another script invoked through a symlink must not trigger the CLI
        const importerPath = join(dir, 'importer.mjs');
        writeFileSync(
            importerPath,
            `import { WASM_MAGIC } from ${JSON.stringify(pathToFileURL(cliViaDirLink).href)};\n`
            + 'process.stdout.write(`imported:${WASM_MAGIC.length}\\n`);\n',
        );
        const importOut = execFileSync(process.execPath, [importerPath], { encoding: 'utf8' });
        assert.equal(importOut, 'imported:4\n');
    } finally {
        rmSync(dir, { recursive: true, force: true });
    }
});

test('CLI supports --transfer-size and --raw-size with --strip and --metric', async () => {
    const { measureBrotliSize, measureGzipSize, measureTransferSize } = await import('./wasm-size-report.mjs');
    const dir = mkdtempSync(join(tmpdir(), 'rune-wasm-transfer-cli-'));
    try {
        const namedWasm = buildSyntheticWasm({ includeNameSection: true });
        const strippedWasm = stripNameSection(namedWasm);
        assert.ok(strippedWasm.length < namedWasm.length);
        const namedPath = join(dir, 'named.wasm');
        const badPath = join(dir, 'bad.wasm');
        writeFileSync(namedPath, namedWasm);
        writeFileSync(badPath, new Uint8Array([0x00, 0x61, 0x73, 0x6d, 1, 0, 0, 0, 0, 16, 4, 0x6e, 0x61, 0x6d, 0x65]));

        const brNamed = measureBrotliSize(namedWasm);
        const brStripped = measureBrotliSize(strippedWasm);
        const gzNamed = measureGzipSize(namedWasm);
        const gzStripped = measureGzipSize(strippedWasm);
        assert.ok(brNamed > 0 && brStripped > 0 && gzNamed > 0 && gzStripped > 0);
        assert.deepEqual(measureTransferSize(namedWasm), { metric: 'brotli', compressed: brNamed, raw: namedWasm.length });
        assert.deepEqual(measureTransferSize(namedWasm, 'gzip'), { metric: 'gzip', compressed: gzNamed, raw: namedWasm.length });

        const run = (args) => execFileSync(process.execPath, [CLI, ...args], { encoding: 'utf8' }).trim();
        assert.equal(run(['--raw-size', namedPath]), String(namedWasm.length));
        assert.equal(run(['--raw-size', '--strip', namedPath]), String(strippedWasm.length));
        assert.equal(run(['--transfer-size', namedPath]), `brotli ${brNamed} ${namedWasm.length}`);
        assert.equal(run(['--transfer-size', '--strip', namedPath]), `brotli ${brStripped} ${strippedWasm.length}`);
        assert.equal(run(['--transfer-size', '--metric', 'brotli', namedPath]), `brotli ${brNamed} ${namedWasm.length}`);
        assert.equal(run(['--transfer-size', '--metric', 'gzip', namedPath]), `gzip ${gzNamed} ${namedWasm.length}`);
        assert.equal(run(['--transfer-size', '--strip', '--metric=gzip', namedPath]), `gzip ${gzStripped} ${strippedWasm.length}`);
        assert.equal(run(['--transfer-size', '--metric', 'gzip', '--strip', namedPath]), `gzip ${gzStripped} ${strippedWasm.length}`);
        assert.equal(run(['--transfer-size', namedPath, '--strip', '--metric', 'gzip']), `gzip ${gzStripped} ${strippedWasm.length}`);
        assert.equal(run(['--brotli-size', namedPath]), String(brNamed));

        for (const badArgs of [
            ['--transfer-size'],
            ['--transfer-size', '--metric'],
            ['--transfer-size', '--metric', 'zstd', namedPath],
            ['--transfer-size', '--metric=zstd', namedPath],
            ['--transfer-size', '--unknown', namedPath],
            ['--raw-size'],
            ['--raw-size', '--unknown', namedPath],
            ['--raw-size', namedPath, '--metric', 'invalid'],
            ['--raw-size', namedPath, '--metric=gzip'],
            ['--brotli-size', namedPath, '--metric', 'gzip'],
        ]) {
            const res = spawnSync(process.execPath, [CLI, ...badArgs], { encoding: 'utf8' });
            assert.equal(res.status, 2, `expected exit 2 for ${badArgs.join(' ')}, got ${res.status}: ${res.stderr}`);
        }

        for (const malformedArgs of [
            ['--transfer-size', '--strip', badPath],
            ['--raw-size', '--strip', badPath],
        ]) {
            const res = spawnSync(process.execPath, [CLI, ...malformedArgs], { encoding: 'utf8' });
            assert.equal(res.status, 1, `expected exit 1 for ${malformedArgs.join(' ')}, got ${res.status}: ${res.stderr}`);
        }
    } finally {
        rmSync(dir, { recursive: true, force: true });
    }
});

test('emits uncapped all_crates, shallow panic_fmt buckets, and packed .rs source_paths', async () => {
    const { classifyPanicFmtSymbol, scanSourcePaths } = await import('./wasm-size-report.mjs');
    assert.equal(classifyPanicFmtSymbol('core::panicking::panic_fmt'), 'panic');
    assert.equal(classifyPanicFmtSymbol('core::result::unwrap_failed'), 'panic');
    assert.equal(classifyPanicFmtSymbol('rune::platform::web::panic_hook::install'), 'panic');
    assert.equal(classifyPanicFmtSymbol('<rune_text::Layout as core::fmt::Debug>::fmt'), 'debug_fmt');
    assert.equal(classifyPanicFmtSymbol('core::fmt::builders::DebugStruct::field'), 'debug_fmt');
    assert.equal(classifyPanicFmtSymbol('core::fmt::write'), 'fmt');
    assert.equal(classifyPanicFmtSymbol('<alloc::string::String as core::fmt::Write>::write_str'), 'fmt');
    assert.equal(classifyPanicFmtSymbol('rune::runtime::paint::draw'), null);

    const p1 = 'crates/rune/src/lib.rs';
    const p2 = 'crates/rune-runtime/src/paint.rs';
    const p3 = '/rustc/abc/library/core/src/panicking.rs';
    const p4 = 'my_app/src/main.rs';
    const packed = new TextEncoder().encode(`value${p1}${p2}\0${p3}\0${p4}\0bare.rs\0${p1}`);
    const scanned = scanSourcePaths([packed], packed.length);
    assert.equal(scanned.count, 5);
    assert.equal(scanned.unique_count, 4);
    assert.equal(scanned.bytes, p1.length * 2 + p2.length + p3.length + p4.length);
    assert.equal(scanned.rune_count, 3);
    assert.equal(scanned.rune_bytes, p1.length * 2 + p2.length);

    // 25 distinct crates plus panic/fmt symbols.
    const names = [
        'core::panicking::panic_fmt',
        'rune::platform::web::panic_hook::install',
        '<rune_text::Layout as core::fmt::Debug>::fmt',
        'core::fmt::write',
    ];
    const bodySizes = [50, 30, 40, 60];
    for (let i = 0; i < 22; i++) {
        names.push(`extra_${String(i).padStart(2, '0')}::run`);
        bodySizes.push(10);
    }
    const codePayload = [...encodeU32(bodySizes.length)];
    for (const sz of bodySizes) {
        codePayload.push(...encodeU32(sz), ...new Array(sz).fill(0x01));
    }
    const wasm = new Uint8Array([
        0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00,
        ...encodeSection(10, codePayload),
        ...encodeSection(11, [...packed]),
        ...encodeNameSection(names.map((n, idx) => [idx, n])),
    ]);
    const report = analyzeWasm(wasm, wasm, { file: 'app_bg.wasm' });
    assert.equal(report.crates.length, 20);
    assert.equal(report.all_crates.length, 25);
    assert.equal(report.total_crates, 25);
    assert.equal(report.panic_fmt.panic.bytes, 51 + 31);
    assert.equal(report.panic_fmt.panic.functions, 2);
    assert.equal(report.panic_fmt.debug_fmt.bytes, 41);
    assert.equal(report.panic_fmt.debug_fmt.functions, 1);
    assert.equal(report.panic_fmt.fmt.bytes, 41 + 61);
    assert.equal(report.panic_fmt.fmt.functions, 2);
    assert.equal(report.panic_fmt.total.bytes, 51 + 31 + 41 + 61);
    assert.equal(report.panic_fmt.total.functions, 4);
    assert.equal(report.source_paths.count, 5);
    assert.equal(report.source_paths.rune_count, 3);

    const text = formatTextReport(report);
    assert.match(text, /Panic\/fmt: 184 bytes/);
    assert.match(text, /Paths:\s+\d+ bytes in 5 \.rs paths .*3 Rune/);
});
