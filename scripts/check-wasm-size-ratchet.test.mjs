import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import test from 'node:test';
import { fileURLToPath } from 'node:url';

import {
    BASELINE_SCHEMA,
    DEFAULT_BASELINE_PATH,
    allowedDelta,
    buildBaseline,
    compareAgainstBaseline,
    formatComparisonMarkdown,
    formatComparisonText,
} from './check-wasm-size-ratchet.mjs';

const CLI = resolve(fileURLToPath(new URL('./check-wasm-size-ratchet.mjs', import.meta.url)));
const REPO_BASELINE = resolve(fileURLToPath(new URL(`../${DEFAULT_BASELINE_PATH}`, import.meta.url)));

function makeReport({
    raw = 5_000_000,
    brotli = 1_500_000,
    hasNameSection = true,
    crates = [
        { crate: 'rune_runtime', bytes: 1_000_000, functions: 500, share: 0.5 },
        { crate: 'rune_runtime_paint', bytes: 400_000, functions: 200, share: 0.2 },
        { crate: 'core', bytes: 600_000, functions: 300, share: 0.3 },
    ],
    allCrates = crates,
    split = null,
} = {}) {
    return {
        file: 'app_bg.wasm',
        sizes: { raw, gzip: Math.floor(raw * 0.4), brotli },
        has_name_section: hasNameSection,
        crates: crates.slice(0, 2),
        all_crates: allCrates,
        ...(split ? { split } : {}),
    };
}

test('allowedDelta uses max(pct, minBytes)', () => {
    assert.equal(allowedDelta(0, { maxGrowthPct: 2, maxGrowthBytes: 16_384 }), 16_384);
    assert.equal(allowedDelta(400_000, { maxGrowthPct: 2, maxGrowthBytes: 16_384 }), 16_384);
    assert.equal(allowedDelta(1_000_000, { maxGrowthPct: 2, maxGrowthBytes: 16_384 }), 20_000);
});

test('fails and names rune_runtime_paint when it grows by 100 KiB', () => {
    const baseReport = makeReport();
    const baseline = buildBaseline(baseReport, { packageName: 'kit-gallery' });
    assert.deepEqual(Object.keys(baseline.crates), ['core', 'rune_runtime', 'rune_runtime_paint']);

    const grown = makeReport({
        crates: [
            { crate: 'rune_runtime', bytes: 1_000_000, functions: 500, share: 0.5 },
            { crate: 'rune_runtime_paint', bytes: 400_000 + 100 * 1024, functions: 210, share: 0.2 },
            { crate: 'core', bytes: 600_000, functions: 300, share: 0.3 },
        ],
    });
    const res = compareAgainstBaseline(grown, baseline);
    assert.equal(res.ok, false);
    assert.equal(res.regressions.length, 1);
    assert.equal(res.regressions[0].name, 'rune_runtime_paint');
    assert.equal(res.regressions[0].delta, 102_400);

    const text = formatComparisonText(res);
    assert.match(text, /FAIL/);
    assert.match(text, /crate:rune_runtime_paint/);
    assert.match(text, /\+102,400 B/);
    assert.match(text, /\+100\.0 KiB/);

    const md = formatComparisonMarkdown(res, { packageName: 'kit-gallery' });
    assert.match(md, /`rune_runtime_paint`/);
    assert.match(md, /\+102,400 B/);
});

test('uses uncapped all_crates and respects max(2%, 16 KiB) boundary and new crates', () => {
    const baseline = buildBaseline(makeReport());
    // 2% of 1,000,000 is 20,000 (passes at exact limit); 16,384 on a 400,000 crate passes;
    // new crate at 16,384 passes; core (3rd crate, omitted from capped `crates`) is still checked.
    const within = makeReport({
        crates: [
            { crate: 'rune_runtime', bytes: 1_020_000, functions: 500 },
            { crate: 'rune_runtime_paint', bytes: 416_384, functions: 200 },
            { crate: 'core', bytes: 616_384, functions: 300 },
            { crate: 'tiny_new', bytes: 16_384, functions: 10 },
        ],
    });
    assert.equal(compareAgainstBaseline(within, baseline).ok, true);

    const over = makeReport({
        crates: [
            { crate: 'rune_runtime', bytes: 1_000_000, functions: 500 },
            { crate: 'rune_runtime_paint', bytes: 400_000, functions: 200 },
            { crate: 'core', bytes: 616_385, functions: 300 },
            { crate: 'big_new', bytes: 20_000, functions: 10 },
        ],
    });
    const res = compareAgainstBaseline(over, baseline);
    assert.equal(res.ok, false);
    assert.deepEqual(res.regressions.map((r) => r.name), ['big_new', 'core']);
    assert.equal(res.regressions[0].isNew, true);
});

test('tracks split main, shared, and lazy chunks for raw and brotli', () => {
    const makeSplit = (mainBr, sharedRaw, settingsBr) => makeReport({
        split: {
            main: { name: 'main', file: 'app_bg.wasm', sizes: { raw: 2_000_000, brotli: mainBr } },
            shared: { name: 'shared', file: 'shared.wasm', sizes: { raw: sharedRaw, brotli: 50_000 } },
            chunks: [
                { name: 'settings', file: 'settings.wasm', sizes: { raw: 200_000, brotli: settingsBr } },
            ],
        },
    });
    const baseline = buildBaseline(makeSplit(700_000, 150_000, 60_000));
    const grown = makeSplit(700_000, 180_000, 90_000);
    const res = compareAgainstBaseline(grown, baseline);
    assert.equal(res.ok, false);
    assert.deepEqual(
        res.regressions.map((r) => `${r.name}:${r.metric}`).sort(),
        ['settings:brotli', 'shared:raw'],
    );
});

test('reports shrinks and only fails on shrinks when requireTighten is true', () => {
    const baseline = buildBaseline(makeReport());
    const shrunk = makeReport({
        crates: [
            { crate: 'rune_runtime', bytes: 900_000, functions: 450 },
            { crate: 'rune_runtime_paint', bytes: 400_000, functions: 200 },
        ],
    });
    const loose = compareAgainstBaseline(shrunk, baseline);
    assert.equal(loose.ok, true);
    assert.deepEqual(loose.shrinks.map((s) => s.name), ['core', 'rune_runtime']);
    assert.equal(loose.shrinks[0].isRemoved, true);

    const strict = compareAgainstBaseline(shrunk, baseline, { requireTighten: true });
    assert.equal(strict.ok, false);
});

test('fails closed when report lacks a name section and baseline tracks crates', () => {
    const baseline = buildBaseline(makeReport());
    const stripped = makeReport({ hasNameSection: false, crates: [], allCrates: [] });
    const res = compareAgainstBaseline(stripped, baseline);
    assert.equal(res.ok, false);
    assert.equal(res.errors.length, 1);
    assert.match(res.errors[0], /name section/);
});

test('CLI supports --allow-missing-baseline, --write-candidate, --update, --summary, and exit codes', () => {
    const dir = mkdtempSync(join(tmpdir(), 'rune-wasm-ratchet-'));
    try {
        const reportPath = join(dir, 'report.json');
        const grownPath = join(dir, 'grown.json');
        const strippedPath = join(dir, 'stripped.json');
        const baselinePath = join(dir, 'perf', 'baseline.json');
        const candidatePath = join(dir, 'out', 'candidate.json');
        const summaryPath = join(dir, 'summary.md');

        writeFileSync(reportPath, JSON.stringify(makeReport()));
        writeFileSync(grownPath, JSON.stringify(makeReport({
            crates: [
                { crate: 'rune_runtime', bytes: 1_000_000, functions: 500 },
                { crate: 'rune_runtime_paint', bytes: 502_400, functions: 210 },
                { crate: 'core', bytes: 600_000, functions: 300 },
            ],
        })));
        writeFileSync(strippedPath, JSON.stringify(makeReport({ hasNameSection: false, crates: [] })));

        const run = (args) => spawnSync(process.execPath, [CLI, ...args], { encoding: 'utf8' });

        // Missing baseline fails by default, skips cleanly with --allow-missing-baseline.
        assert.equal(run(['--report', reportPath, '--baseline', baselinePath]).status, 1);
        const skip = run([
            '--report', reportPath,
            '--baseline', baselinePath,
            '--package', 'kit-gallery',
            '--allow-missing-baseline',
            '--write-candidate', candidatePath,
            '--summary', summaryPath,
        ]);
        assert.equal(skip.status, 0, skip.stderr);
        assert.match(skip.stdout, /SKIP/);
        assert.equal(existsSync(candidatePath), true);
        assert.match(readFileSync(summaryPath, 'utf8'), /no baseline/);

        // --update refuses stripped reports unless --allow-unnamed is passed.
        assert.equal(run(['--report', strippedPath, '--baseline', baselinePath, '--update']).status, 1);
        const upd = run(['--report', reportPath, '--baseline', baselinePath, '--package', 'kit-gallery', '--update']);
        assert.equal(upd.status, 0, upd.stderr);
        assert.equal(existsSync(baselinePath), true);

        // Passing report exits 0; +100 KiB rune_runtime_paint exits 1 and names the crate.
        assert.equal(run(['--report', reportPath, '--baseline', baselinePath]).status, 0);
        const fail = run(['--report', grownPath, '--baseline', baselinePath, '--summary', summaryPath]);
        assert.equal(fail.status, 1);
        assert.match(fail.stdout, /rune_runtime_paint/);
        assert.match(readFileSync(summaryPath, 'utf8'), /Growth over threshold/);

        // Bad CLI args exit 2.
        assert.equal(run([]).status, 2);
        assert.equal(run(['--report', reportPath, '--max-growth-pct', '-1']).status, 2);
        assert.equal(run(['--report', reportPath, '--bogus']).status, 2);
    } finally {
        rmSync(dir, { recursive: true, force: true });
    }
});

test('checked-in perf/wasm-size-baseline.json is valid and catches +100 KiB in rune_runtime_paint', () => {
    assert.equal(existsSync(REPO_BASELINE), true, `missing ${DEFAULT_BASELINE_PATH}`);
    const baseline = JSON.parse(readFileSync(REPO_BASELINE, 'utf8'));
    assert.equal(baseline.schema, BASELINE_SCHEMA);
    assert.equal(baseline.package, 'kit-gallery');
    assert.ok(baseline.modules?.main?.raw > 0);
    assert.ok(baseline.modules?.main?.brotli > 0);
    const crateNames = Object.keys(baseline.crates ?? {});
    assert.ok(crateNames.length > 20, 'expected uncapped per-crate baseline');
    assert.deepEqual(
        crateNames,
        [...crateNames].sort((a, b) => (a < b ? -1 : a > b ? 1 : 0)),
        'expected baseline crates to stay sorted',
    );
    assert.ok(baseline.crates.rune_runtime > 0);
    assert.ok(baseline.crates.rune_runtime_paint > 0);

    const makeFromBaseline = (paintDelta = 0) => makeReport({
        raw: baseline.modules.main.raw + paintDelta,
        brotli: baseline.modules.main.brotli,
        crates: crateNames.map((crate) => ({
            crate,
            bytes: baseline.crates[crate] + (crate === 'rune_runtime_paint' ? paintDelta : 0),
        })),
    });

    assert.equal(compareAgainstBaseline(makeFromBaseline(0), baseline).ok, true);
    const grown = compareAgainstBaseline(makeFromBaseline(100 * 1024), baseline);
    assert.equal(grown.ok, false);
    assert.ok(grown.regressions.some((r) => r.kind === 'crate' && r.name === 'rune_runtime_paint' && r.delta === 102_400));
});
