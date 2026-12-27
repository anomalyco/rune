#!/usr/bin/env node
// Zero-dependency per-crate and per-module WebAssembly size ratchet for
// `scripts/web-build.sh --size --report-json` (and `scripts/wasm-size-report.mjs --json`).
// Exports pure functions for unit tests and runs as a CLI directly.

import { appendFileSync, existsSync, mkdirSync, readFileSync, realpathSync, writeFileSync } from 'node:fs';
import { dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

export const BASELINE_SCHEMA = 1;
export const DEFAULT_BASELINE_PATH = 'perf/wasm-size-baseline.json';
export const DEFAULT_THRESHOLDS = Object.freeze({
    maxGrowthPct: 2,
    maxGrowthBytes: 16 * 1024,
});

const fmtInt = (n) => Math.round(n).toLocaleString('en-US');
const fmtSigned = (n) => `${n >= 0 ? '+' : '-'}${fmtInt(Math.abs(n))}`;
const fmtKiB = (n) => `${n >= 0 ? '+' : '-'}${(Math.abs(n) / 1024).toFixed(1)} KiB`;
const fmtPct = (pct) => (pct === null ? 'new' : `${pct >= 0 ? '+' : ''}${pct.toFixed(1)}%`);

function isFiniteNonNeg(v) {
    return typeof v === 'number' && Number.isFinite(v) && v >= 0;
}

function readCrateBytes(entry, name, label) {
    if (isFiniteNonNeg(entry)) return entry;
    if (entry && typeof entry === 'object' && isFiniteNonNeg(entry.bytes)) return entry.bytes;
    throw new Error(`Invalid crate byte count for "${name}" in ${label}`);
}

function readModuleSizes(entry, name, label) {
    if (!entry || typeof entry !== 'object') {
        throw new Error(`Invalid module entry "${name}" in ${label}`);
    }
    const raw = entry.raw;
    if (!isFiniteNonNeg(raw)) {
        throw new Error(`Invalid raw byte count for module "${name}" in ${label}`);
    }
    const brotli = entry.brotli === null || entry.brotli === undefined ? null : entry.brotli;
    if (brotli !== null && !isFiniteNonNeg(brotli)) {
        throw new Error(`Invalid brotli byte count for module "${name}" in ${label}`);
    }
    return { raw, brotli };
}

function sortedObject(entries) {
    const out = {};
    for (const [k, v] of [...entries].sort((a, b) => (a[0] < b[0] ? -1 : a[0] > b[0] ? 1 : 0))) {
        out[k] = v;
    }
    return out;
}

export function resolveThresholds(baseline, overrides = {}) {
    const bt = baseline && typeof baseline.thresholds === 'object' && baseline.thresholds !== null
        ? baseline.thresholds
        : {};
    const maxGrowthPct = overrides.maxGrowthPct ?? bt.max_growth_pct ?? DEFAULT_THRESHOLDS.maxGrowthPct;
    const maxGrowthBytes = overrides.maxGrowthBytes ?? bt.max_growth_bytes ?? DEFAULT_THRESHOLDS.maxGrowthBytes;
    if (!isFiniteNonNeg(maxGrowthPct)) {
        throw new Error(`Invalid maxGrowthPct threshold: ${maxGrowthPct}`);
    }
    if (!isFiniteNonNeg(maxGrowthBytes)) {
        throw new Error(`Invalid maxGrowthBytes threshold: ${maxGrowthBytes}`);
    }
    return { maxGrowthPct, maxGrowthBytes };
}

export function allowedDelta(baseBytes, thresholds = DEFAULT_THRESHOLDS) {
    return Math.max(thresholds.maxGrowthBytes, Math.floor((baseBytes * thresholds.maxGrowthPct) / 100));
}

export function extractSnapshot(report, { packageName = null } = {}) {
    if (!report || typeof report !== 'object' || !report.sizes || !isFiniteNonNeg(report.sizes.raw)) {
        throw new Error('Invalid wasm size report: missing numeric sizes.raw');
    }

    const moduleEntries = [];
    if (report.split && typeof report.split === 'object') {
        if (!report.split.main || !report.split.main.sizes) {
            throw new Error('Invalid wasm size report: split.main.sizes is missing');
        }
        moduleEntries.push(['main', readModuleSizes(report.split.main.sizes, 'main', 'report.split')]);
        if (report.split.shared && report.split.shared.sizes) {
            moduleEntries.push(['shared', readModuleSizes(report.split.shared.sizes, 'shared', 'report.split')]);
        }
        if (Array.isArray(report.split.chunks)) {
            for (const chunk of report.split.chunks) {
                const rawName = String(chunk?.name || chunk?.file || '');
                if (!rawName) throw new Error('Invalid wasm size report: split chunk missing name');
                const key = rawName === 'main' || rawName === 'shared' ? `chunk:${rawName}` : rawName;
                moduleEntries.push([key, readModuleSizes(chunk.sizes, key, 'report.split.chunks')]);
            }
        }
    } else {
        moduleEntries.push(['main', readModuleSizes(report.sizes, 'main', 'report')]);
    }

    const crateRows = Array.isArray(report.all_crates)
        ? report.all_crates
        : Array.isArray(report.crates)
            ? report.crates
            : [];
    const crateEntries = [];
    for (const row of crateRows) {
        if (!row || typeof row.crate !== 'string' || !row.crate) {
            throw new Error('Invalid wasm size report: crate row missing crate name');
        }
        crateEntries.push([row.crate, readCrateBytes(row.bytes, row.crate, 'report')]);
    }

    return {
        schema: BASELINE_SCHEMA,
        package: packageName,
        has_name_section: Boolean(report.has_name_section),
        modules: sortedObject(moduleEntries),
        crates: sortedObject(crateEntries),
    };
}

export function buildBaseline(report, { packageName = null, thresholds = DEFAULT_THRESHOLDS } = {}) {
    const snap = extractSnapshot(report, { packageName });
    const resolved = resolveThresholds(null, thresholds);
    const baseline = {
        schema: BASELINE_SCHEMA,
        ...(packageName ? { package: packageName } : {}),
        thresholds: {
            max_growth_pct: resolved.maxGrowthPct,
            max_growth_bytes: resolved.maxGrowthBytes,
        },
        modules: snap.modules,
        crates: snap.crates,
    };
    return baseline;
}

export function compareAgainstBaseline(report, baseline, options = {}) {
    if (!baseline || typeof baseline !== 'object') {
        throw new Error('Invalid baseline: root must be an object');
    }
    if (baseline.schema !== undefined && baseline.schema !== BASELINE_SCHEMA) {
        throw new Error(`Unsupported baseline schema ${baseline.schema} (expected ${BASELINE_SCHEMA})`);
    }
    const thresholds = resolveThresholds(baseline, options);
    const requireTighten = Boolean(options.requireTighten);
    const snapshot = extractSnapshot(report, { packageName: options.packageName ?? baseline.package ?? null });

    const baseModulesRaw = baseline.modules && typeof baseline.modules === 'object' ? baseline.modules : {};
    const baseCratesRaw = baseline.crates && typeof baseline.crates === 'object' ? baseline.crates : {};

    const baseModules = {};
    for (const [name, val] of Object.entries(baseModulesRaw)) {
        baseModules[name] = readModuleSizes(val, name, 'baseline.modules');
    }
    const baseCrates = {};
    for (const [name, val] of Object.entries(baseCratesRaw)) {
        baseCrates[name] = readCrateBytes(val, name, 'baseline.crates');
    }

    const errors = [];
    const warnings = [];
    const regressions = [];
    const shrinks = [];

    const recordDelta = (kind, name, metric, base, current, hasBase, hasCurrent) => {
        const delta = current - base;
        const limit = allowedDelta(base, thresholds);
        const pct = base > 0 ? (delta / base) * 100 : null;
        const item = {
            kind,
            name,
            metric,
            base,
            current,
            delta,
            pct,
            limit,
            isNew: !hasBase && hasCurrent,
            isRemoved: hasBase && !hasCurrent,
        };
        if (delta > limit) regressions.push(item);
        else if (delta < -limit) shrinks.push(item);
    };

    const moduleNames = new Set([...Object.keys(baseModules), ...Object.keys(snapshot.modules)]);
    for (const name of moduleNames) {
        const hasBase = Object.hasOwn(baseModules, name);
        const hasCur = Object.hasOwn(snapshot.modules, name);
        const bm = hasBase ? baseModules[name] : { raw: 0, brotli: 0 };
        const cm = hasCur ? snapshot.modules[name] : { raw: 0, brotli: 0 };
        recordDelta('module', name, 'raw', bm.raw, cm.raw, hasBase, hasCur);
        if (hasBase && hasCur && bm.brotli !== null && cm.brotli === null) {
            warnings.push(`Module "${name}" has no Brotli size in the current report; skipped Brotli check.`);
        } else if (bm.brotli !== null && cm.brotli !== null) {
            recordDelta('module', name, 'brotli', bm.brotli, cm.brotli, hasBase, hasCur);
        }
    }

    const hasBaseCrates = Object.keys(baseCrates).length > 0;
    if (hasBaseCrates && !snapshot.has_name_section) {
        errors.push(
            'Report is missing a wasm name section; cannot verify per-crate baseline '
            + '(generate with `scripts/web-build.sh --size --report-json` or pass `--named`).',
        );
    } else {
        const crateNames = new Set([...Object.keys(baseCrates), ...Object.keys(snapshot.crates)]);
        for (const name of crateNames) {
            const hasBase = Object.hasOwn(baseCrates, name);
            const hasCur = Object.hasOwn(snapshot.crates, name);
            const base = hasBase ? baseCrates[name] : 0;
            const cur = hasCur ? snapshot.crates[name] : 0;
            recordDelta('crate', name, 'code', base, cur, hasBase, hasCur);
        }
    }

    regressions.sort((a, b) => b.delta - a.delta || a.name.localeCompare(b.name) || a.metric.localeCompare(b.metric));
    shrinks.sort((a, b) => a.delta - b.delta || a.name.localeCompare(b.name) || a.metric.localeCompare(b.metric));

    const ok = errors.length === 0 && regressions.length === 0 && (!requireTighten || shrinks.length === 0);
    return { ok, thresholds, requireTighten, errors, warnings, regressions, shrinks, snapshot };
}

function formatItemLine(item) {
    const label = item.kind === 'module' ? `module:${item.name} (${item.metric})` : `crate:${item.name}`;
    const tag = item.isNew ? ' [new]' : item.isRemoved ? ' [removed]' : '';
    return `  ${label}${tag}: ${fmtInt(item.base)} -> ${fmtInt(item.current)} B `
        + `(${fmtSigned(item.delta)} B / ${fmtKiB(item.delta)}, ${fmtPct(item.pct)}; limit ±${fmtInt(item.limit)} B)`;
}

export function formatComparisonText(result, { baselinePath = DEFAULT_BASELINE_PATH } = {}) {
    const lines = [];
    const { maxGrowthPct, maxGrowthBytes } = result.thresholds;
    const status = result.ok ? 'PASS' : 'FAIL';
    lines.push(
        `Wasm size ratchet: ${status} (baseline: ${baselinePath}, `
        + `threshold: max(${maxGrowthPct}%, ${fmtInt(maxGrowthBytes)} B))`,
    );
    for (const err of result.errors) lines.push(`  error: ${err}`);
    for (const warn of result.warnings) lines.push(`  warning: ${warn}`);
    if (result.regressions.length > 0) {
        lines.push(`Regressions (${result.regressions.length}):`);
        for (const item of result.regressions) lines.push(formatItemLine(item));
        lines.push(`If this growth is intentional, refresh ${baselinePath} with --update in the same PR.`);
    }
    if (result.shrinks.length > 0) {
        const heading = result.requireTighten
            ? `Shrinks requiring baseline update (${result.shrinks.length}):`
            : `Shrinks past threshold (${result.shrinks.length}, optional baseline tighten with --update):`;
        lines.push(heading);
        for (const item of result.shrinks) lines.push(formatItemLine(item));
    }
    return lines.join('\n');
}

function formatMarkdownTable(items) {
    const rows = [
        '| Entry | Metric | Baseline (B) | Current (B) | Delta | Limit (B) |',
        '| --- | --- | ---: | ---: | ---: | ---: |',
    ];
    for (const item of items) {
        const tag = item.isNew ? ' *(new)*' : item.isRemoved ? ' *(removed)*' : '';
        const entry = item.kind === 'module' ? `module \`${item.name}\`${tag}` : `\`${item.name}\`${tag}`;
        rows.push(
            `| ${entry} | ${item.metric} | ${fmtInt(item.base)} | ${fmtInt(item.current)} `
            + `| ${fmtSigned(item.delta)} B (${fmtKiB(item.delta)}, ${fmtPct(item.pct)}) | ±${fmtInt(item.limit)} |`,
        );
    }
    return rows.join('\n');
}

export function formatComparisonMarkdown(result, { baselinePath = DEFAULT_BASELINE_PATH, packageName = null } = {}) {
    const title = packageName ? `Wasm size ratchet — \`${packageName}\`` : 'Wasm size ratchet';
    const { maxGrowthPct, maxGrowthBytes } = result.thresholds;
    const lines = [
        `### ${title}: ${result.ok ? 'PASS' : 'FAIL'}`,
        '',
        `Baseline: \`${baselinePath}\` · Threshold: \`max(${maxGrowthPct}%, ${fmtInt(maxGrowthBytes)} B)\``,
    ];
    for (const err of result.errors) lines.push('', `- **Error:** ${err}`);
    for (const warn of result.warnings) lines.push('', `- **Warning:** ${warn}`);
    if (result.regressions.length > 0) {
        lines.push('', '#### Growth over threshold', '', formatMarkdownTable(result.regressions));
        lines.push('', `If intentional, update \`${baselinePath}\` with \`--update\` (or copy the uploaded candidate baseline artifact).`);
    }
    if (result.shrinks.length > 0) {
        lines.push('', '#### Shrinks past threshold', '', formatMarkdownTable(result.shrinks));
    }
    if (result.ok && result.regressions.length === 0 && result.shrinks.length === 0) {
        lines.push('', 'All tracked modules and crates are within threshold.');
    }
    lines.push('');
    return lines.join('\n');
}

function writeJson(filePath, value) {
    mkdirSync(dirname(resolve(filePath)), { recursive: true });
    writeFileSync(filePath, `${JSON.stringify(value, null, 2)}\n`, 'utf8');
}

function appendSummary(summaryPath, text) {
    if (!summaryPath) return;
    mkdirSync(dirname(resolve(summaryPath)), { recursive: true });
    appendFileSync(summaryPath, `${text}\n`, 'utf8');
}

function parseNumberArg(flag, raw) {
    if (raw === undefined) throw new Error(`${flag} requires a numeric value`);
    const n = Number(raw);
    if (!Number.isFinite(n) || n < 0) throw new Error(`invalid ${flag} value: ${raw}`);
    return n;
}

function runCli(argv) {
    let reportPath = null;
    let baselinePath = DEFAULT_BASELINE_PATH;
    let packageName = null;
    let candidatePath = null;
    let summaryPath = null;
    let update = false;
    let allowMissing = false;
    let allowUnnamed = false;
    let requireTighten = false;
    let maxGrowthPct;
    let maxGrowthBytes;

    try {
        for (let i = 0; i < argv.length; i++) {
            const arg = argv[i];
            if (arg === '--report' && i + 1 < argv.length) reportPath = argv[++i];
            else if (arg === '--baseline' && i + 1 < argv.length) baselinePath = argv[++i];
            else if (arg === '--package' && i + 1 < argv.length) packageName = argv[++i];
            else if (arg === '--write-candidate' && i + 1 < argv.length) candidatePath = argv[++i];
            else if (arg === '--summary' && i + 1 < argv.length) summaryPath = argv[++i];
            else if (arg === '--update') update = true;
            else if (arg === '--allow-missing-baseline') allowMissing = true;
            else if (arg === '--allow-unnamed') allowUnnamed = true;
            else if (arg === '--require-tighten') requireTighten = true;
            else if (arg === '--max-growth-pct') maxGrowthPct = parseNumberArg(arg, argv[++i]);
            else if (arg === '--max-growth-bytes') maxGrowthBytes = parseNumberArg(arg, argv[++i]);
            else throw new Error(`unknown or incomplete option: ${arg}`);
        }
    } catch (err) {
        console.error(`error: ${err.message}`);
        process.exit(2);
    }

    if (!reportPath) {
        console.error(
            'usage: check-wasm-size-ratchet.mjs --report FILE [--baseline FILE] [--package NAME] '
            + '[--update] [--allow-missing-baseline] [--write-candidate FILE] [--summary FILE] '
            + '[--max-growth-pct N] [--max-growth-bytes N] [--require-tighten]',
        );
        process.exit(2);
    }

    let report;
    try {
        report = JSON.parse(readFileSync(reportPath, 'utf8'));
    } catch (err) {
        console.error(`error: failed to read report ${reportPath}: ${err.message}`);
        process.exit(1);
    }

    const existingBaseline = existsSync(baselinePath)
        ? (() => {
            try {
                return JSON.parse(readFileSync(baselinePath, 'utf8'));
            } catch (err) {
                console.error(`error: failed to read baseline ${baselinePath}: ${err.message}`);
                process.exit(1);
            }
        })()
        : null;

    const overrides = {
        ...(maxGrowthPct !== undefined ? { maxGrowthPct } : {}),
        ...(maxGrowthBytes !== undefined ? { maxGrowthBytes } : {}),
    };
    const effectivePkg = packageName ?? existingBaseline?.package ?? null;

    let candidate;
    try {
        const thresholds = resolveThresholds(existingBaseline, overrides);
        candidate = buildBaseline(report, { packageName: effectivePkg, thresholds });
    } catch (err) {
        console.error(`error: ${err.message}`);
        process.exit(1);
    }

    if (candidatePath) {
        writeJson(candidatePath, candidate);
    }

    if (update) {
        if (!report.has_name_section && !allowUnnamed) {
            console.error(
                'error: refusing to write baseline from a report without a wasm name section '
                + '(pass --allow-unnamed to override)',
            );
            process.exit(1);
        }
        writeJson(baselinePath, candidate);
        process.stdout.write(
            `Updated ${baselinePath} (${Object.keys(candidate.modules).length} module(s), `
            + `${Object.keys(candidate.crates).length} crate(s)).\n`,
        );
        return;
    }

    if (!existingBaseline) {
        const msg = `No wasm size baseline found at ${baselinePath}. `
            + `Seed it with --update${candidatePath ? ` (candidate written to ${candidatePath})` : ''}.`;
        if (allowMissing) {
            process.stdout.write(`Wasm size ratchet: SKIP — ${msg}\n`);
            const main = candidate.modules.main;
            const brPart = main.brotli !== null ? `${fmtInt(main.brotli)} B brotli` : 'brotli n/a';
            appendSummary(
                summaryPath,
                [
                    `### Wasm size ratchet${effectivePkg ? ` — \`${effectivePkg}\`` : ''}: SKIP (no baseline)`,
                    '',
                    `No baseline exists at \`${baselinePath}\` yet. Measured \`main\`: **${fmtInt(main.raw)} B** raw / **${brPart}** across **${Object.keys(candidate.crates).length}** crates.`,
                    'Commit the uploaded `wasm-size-baseline.candidate.json` as `perf/wasm-size-baseline.json` (or run `scripts/check-wasm-size-ratchet.mjs --update`) to start enforcing the ratchet.',
                    '',
                ].join('\n'),
            );
            return;
        }
        console.error(`error: ${msg}`);
        process.exit(1);
    }

    let result;
    try {
        result = compareAgainstBaseline(report, existingBaseline, {
            ...overrides,
            packageName: effectivePkg,
            requireTighten,
        });
    } catch (err) {
        console.error(`error: ${err.message}`);
        process.exit(1);
    }

    const text = formatComparisonText(result, { baselinePath });
    process.stdout.write(`${text}\n`);
    appendSummary(summaryPath, formatComparisonMarkdown(result, { baselinePath, packageName: effectivePkg }));
    if (!result.ok) process.exit(1);
}

function resolveRealPath(filePath) {
    const resolved = resolve(filePath);
    try {
        return realpathSync(resolved);
    } catch {
        return resolved;
    }
}

if (process.argv[1] && resolveRealPath(process.argv[1]) === resolveRealPath(fileURLToPath(import.meta.url))) {
    runCli(process.argv.slice(2));
}
