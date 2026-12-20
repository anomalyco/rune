#!/usr/bin/env node
// Local documentation link checker for top-level guides, crate READMEs, docs/, and examples/README.md.
//
// Verifies that relative file/directory links resolve inside the repository and that `#anchor`
// fragments targeting Markdown files match a GitHub-style heading slug in the target file.
// Fenced code blocks, inline code spans, external URLs, and historical CHANGELOG.md are skipped.
//
// Every run first checks the parser against built-in samples (`--self-test` runs only the samples).
//
// Usage: node scripts/check-doc-links.mjs [--self-test] [repo-root]

import { existsSync, readdirSync, readFileSync, realpathSync, statSync } from 'node:fs';
import { dirname, extname, join, normalize, relative, resolve, sep } from 'node:path';
import { fileURLToPath } from 'node:url';

const SKIP_TOP_LEVEL = new Set(['CHANGELOG.md']);
const EXTERNAL_SCHEME_RE = /^(?:[a-zA-Z][a-zA-Z0-9+.-]*:|\/\/)/;

function slugifyHeading(heading) {
    const plain = heading
        .trim()
        .replace(/\s+#+\s*$/, '')
        .replace(/!\[([^\]]*)\]\([^)]*\)/g, '$1')
        .replace(/\[([^\]]+)\]\([^)]*\)/g, '$1')
        .replace(/`([^`]*)`/g, '$1')
        .replace(/<[^>]+>/g, '')
        .toLowerCase();
    return plain
        .replace(/[^\p{L}\p{N}\s_-]/gu, '')
        .replace(/\s+/g, '-');
}

export function extractHeadingAnchors(markdown) {
    const anchors = new Set();
    const counts = new Map();
    const lines = markdown.replace(/\r\n/g, '\n').split('\n');
    let fence = null;

    for (const line of lines) {
        const fenceMatch = line.match(/^\s{0,3}(`{3,}|~{3,})/);
        if (fenceMatch) {
            const marker = fenceMatch[1];
            if (!fence) {
                fence = { ch: marker[0], len: marker.length };
            } else if (marker[0] === fence.ch && marker.length >= fence.len && /^\s*$/.test(line.slice(fenceMatch[0].length))) {
                fence = null;
            }
            continue;
        }
        if (fence) continue;

        const headingMatch = line.match(/^\s{0,3}#{1,6}\s+(.+)$/);
        if (!headingMatch) continue;
        const base = slugifyHeading(headingMatch[1]);
        if (!base) continue;
        const prev = counts.get(base);
        if (prev === undefined) {
            counts.set(base, 0);
            anchors.add(base);
        } else {
            const next = prev + 1;
            counts.set(base, next);
            anchors.add(`${base}-${next}`);
        }
    }
    return anchors;
}

function skipInlineCode(line, start) {
    let ticks = 0;
    while (start + ticks < line.length && line[start + ticks] === '`') ticks++;
    const closer = '`'.repeat(ticks);
    const end = line.indexOf(closer, start + ticks);
    if (end === -1) return start + ticks;
    return end + ticks;
}

function parseLinkDestination(line, openParen) {
    let i = openParen + 1;
    const n = line.length;
    while (i < n && (line[i] === ' ' || line[i] === '\t')) i++;
    if (i >= n) return null;

    let dest = '';
    if (line[i] === '<') {
        const close = line.indexOf('>', i + 1);
        if (close === -1) return null;
        dest = line.slice(i + 1, close);
        i = close + 1;
        while (i < n && line[i] !== ')') i++;
        if (i >= n) return null;
        return { dest: dest.trim(), end: i + 1 };
    }

    let depth = 0;
    const start = i;
    while (i < n) {
        const ch = line[i];
        if (ch === '\\' && i + 1 < n) {
            i += 2;
            continue;
        }
        if (ch === '(') {
            depth++;
        } else if (ch === ')') {
            if (depth === 0) {
                dest = line.slice(start, i);
                return { dest: dest.trim(), end: i + 1 };
            }
            depth--;
        } else if ((ch === ' ' || ch === '\t') && depth === 0) {
            dest = line.slice(start, i);
            while (i < n && line[i] !== ')') i++;
            if (i >= n) return null;
            return { dest: dest.trim(), end: i + 1 };
        }
        i++;
    }
    return null;
}

export function extractMarkdownLinks(markdown) {
    const links = [];
    const lines = markdown.replace(/\r\n/g, '\n').split('\n');
    let fence = null;

    for (let idx = 0; idx < lines.length; idx++) {
        const line = lines[idx];
        const fenceMatch = line.match(/^\s{0,3}(`{3,}|~{3,})/);
        if (fenceMatch) {
            const marker = fenceMatch[1];
            if (!fence) {
                fence = { ch: marker[0], len: marker.length };
            } else if (marker[0] === fence.ch && marker.length >= fence.len && /^\s*$/.test(line.slice(fenceMatch[0].length))) {
                fence = null;
            }
            continue;
        }
        if (fence) continue;

        let i = 0;
        const n = line.length;
        while (i < n) {
            const ch = line[i];
            if (ch === '\\' && i + 1 < n) {
                i += 2;
                continue;
            }
            if (ch === '`') {
                i = skipInlineCode(line, i);
                continue;
            }
            if (ch === '[') {
                // Scan balanced link label, skipping inline code spans inside the label (e.g. [`foo`](bar)).
                let j = i + 1;
                let brackets = 1;
                while (j < n && brackets > 0) {
                    if (line[j] === '\\' && j + 1 < n) {
                        j += 2;
                        continue;
                    }
                    if (line[j] === '`') {
                        j = skipInlineCode(line, j);
                        continue;
                    }
                    if (line[j] === '[') brackets++;
                    else if (line[j] === ']') brackets--;
                    j++;
                }
                if (brackets === 0 && j < n && line[j] === '(') {
                    const parsed = parseLinkDestination(line, j);
                    if (parsed && parsed.dest.length > 0) {
                        links.push({ line: idx + 1, target: parsed.dest });
                        i = parsed.end;
                        continue;
                    }
                }
            }
            i++;
        }
    }
    return links;
}

export function checkMarkdownContent(relFile, markdown, { exists, isFile, readText, anchorCache }) {
    const errors = [];
    const baseDir = dirname(relFile);

    function getAnchors(targetRel) {
        if (anchorCache.has(targetRel)) return anchorCache.get(targetRel);
        const text = readText(targetRel);
        const anchors = extractHeadingAnchors(text);
        anchorCache.set(targetRel, anchors);
        return anchors;
    }

    for (const { line, target } of extractMarkdownLinks(markdown)) {
        if (EXTERNAL_SCHEME_RE.test(target)) continue;

        const hashIdx = target.indexOf('#');
        const rawPath = hashIdx === -1 ? target : target.slice(0, hashIdx);
        const anchor = hashIdx === -1 ? null : target.slice(hashIdx + 1);

        let decodedPath = rawPath;
        try {
            decodedPath = decodeURIComponent(rawPath);
        } catch {
            // Keep rawPath if percent-encoding is malformed; existence check will catch it if invalid.
        }

        const targetRel = decodedPath === ''
            ? relFile
            : normalize(baseDir === '.' ? decodedPath : `${baseDir}/${decodedPath}`).split(sep).join('/');

        if (targetRel === '..' || targetRel.startsWith('../')) {
            errors.push(`${relFile}:${line}: link escapes repository: ${target}`);
            continue;
        }

        if (!exists(targetRel)) {
            errors.push(`${relFile}:${line}: missing target: ${target}`);
            continue;
        }

        if (anchor && isFile(targetRel) && extname(targetRel).toLowerCase() === '.md') {
            let decodedAnchor = anchor;
            try {
                decodedAnchor = decodeURIComponent(anchor);
            } catch {
                // Keep raw anchor.
            }
            const anchors = getAnchors(targetRel);
            if (!anchors.has(decodedAnchor.toLowerCase())) {
                errors.push(`${relFile}:${line}: missing anchor #${anchor} in ${targetRel}`);
            }
        }
    }
    return errors;
}

function collectDocFiles(repo) {
    const files = [];

    for (const entry of readdirSync(repo, { withFileTypes: true })) {
        if (entry.isFile() && entry.name.endsWith('.md') && !SKIP_TOP_LEVEL.has(entry.name)) {
            files.push(entry.name);
        }
    }

    const docsDir = join(repo, 'docs');
    if (existsSync(docsDir) && statSync(docsDir).isDirectory()) {
        for (const entry of readdirSync(docsDir, { withFileTypes: true })) {
            if (entry.isFile() && entry.name.endsWith('.md')) {
                files.push(`docs/${entry.name}`);
            }
        }
    }

    const cratesDir = join(repo, 'crates');
    if (existsSync(cratesDir) && statSync(cratesDir).isDirectory()) {
        for (const entry of readdirSync(cratesDir, { withFileTypes: true })) {
            if (!entry.isDirectory()) continue;
            const readme = join(cratesDir, entry.name, 'README.md');
            if (existsSync(readme) && statSync(readme).isFile()) {
                files.push(`crates/${entry.name}/README.md`);
            }
        }
    }

    const examplesReadme = join(repo, 'examples', 'README.md');
    if (existsSync(examplesReadme) && statSync(examplesReadme).isFile()) {
        files.push('examples/README.md');
    }

    files.sort();
    return files;
}

function selfTest() {
    const files = new Map([
        ['README.md', [
            '# Guide',
            '## Section One',
            '## Section One',
            'See [`ok`](src/lib.rs), [dir](src), [anchor](#section-one), [dup](#section-one-1), [ext](https://example.com), [mail](mailto:a@b.com).',
            'Inline code `[ignored](does/not/exist.rs)` must not trigger.',
            '```md',
            '[fenced](also/missing.rs)',
            '```',
            'Broken: [gone](src/missing.rs) and [bad-anchor](README.md#nope).',
        ].join('\n')],
        ['crates/foo/README.md', [
            '# Foo',
            'Up to [root](../../README.md#section-one) and [missing](../../no-such.md).',
        ].join('\n')],
        ['src/lib.rs', '// ok\n'],
    ]);
    const dirs = new Set(['src', 'crates', 'crates/foo']);
    const ctx = {
        exists: (rel) => files.has(rel) || dirs.has(rel),
        isFile: (rel) => files.has(rel),
        readText: (rel) => files.get(rel) ?? '',
        anchorCache: new Map(),
    };

    const gotRoot = checkMarkdownContent('README.md', files.get('README.md'), ctx);
    const wantRoot = [
        'README.md:9: missing target: src/missing.rs',
        'README.md:9: missing anchor #nope in README.md',
    ];
    const gotCrate = checkMarkdownContent('crates/foo/README.md', files.get('crates/foo/README.md'), ctx);
    const wantCrate = [
        'crates/foo/README.md:2: missing target: ../../no-such.md',
    ];

    const failures = [];
    if (JSON.stringify(gotRoot) !== JSON.stringify(wantRoot)) {
        failures.push(`root errors = ${JSON.stringify(gotRoot)}, want ${JSON.stringify(wantRoot)}`);
    }
    if (JSON.stringify(gotCrate) !== JSON.stringify(wantCrate)) {
        failures.push(`crate errors = ${JSON.stringify(gotCrate)}, want ${JSON.stringify(wantCrate)}`);
    }
    if (failures.length > 0) {
        console.error(`check-doc-links: self-test failed:\n  ${failures.join('\n  ')}`);
        return false;
    }
    console.log('check-doc-links: self-test passed');
    return true;
}

function scan(repo) {
    const docFiles = collectDocFiles(repo);
    if (docFiles.length === 0) {
        console.error('check-doc-links: no markdown files found');
        return 2;
    }

    const anchorCache = new Map();
    const ctx = {
        exists: (rel) => existsSync(join(repo, rel)),
        isFile: (rel) => {
            try {
                return statSync(join(repo, rel)).isFile();
            } catch {
                return false;
            }
        },
        readText: (rel) => readFileSync(join(repo, rel), 'utf8'),
        anchorCache,
    };

    const errors = [];
    for (const rel of docFiles) {
        const markdown = readFileSync(join(repo, rel), 'utf8');
        errors.push(...checkMarkdownContent(rel, markdown, ctx));
    }

    if (errors.length > 0) {
        for (const err of errors) console.error(`error: ${err}`);
        console.error(`check-doc-links: ${errors.length} broken link(s) across ${docFiles.length} doc files`);
        return 1;
    }
    console.log(`check-doc-links: ${docFiles.length} doc files: 0 broken links`);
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
