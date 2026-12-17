import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { chmodSync, existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { delimiter, join, resolve } from 'node:path';
import test from 'node:test';
import { fileURLToPath } from 'node:url';

const SCRIPT = resolve(fileURLToPath(new URL('./web-build.sh', import.meta.url)));
const toPosix = (p) => p.replace(/\\/g, '/');
const FACES = ['Inter-Regular.ttf', 'Inter-Medium.ttf', 'Inter-SemiBold.ttf'];

function makeStubWorkspace(feature) {
    const dir = mkdtempSync(join(tmpdir(), 'rune-web-build-embedded-fonts-'));
    const bin = join(dir, 'bin');
    const target = join(dir, 'target');
    const out = join(dir, 'out');
    const vendorPkgDir = join(dir, 'vendor', 'rune-ui-text-fonts-0.1.0');
    const webDir = join(vendorPkgDir, 'assets', 'web');
    mkdirSync(bin, { recursive: true });
    mkdirSync(target, { recursive: true });
    mkdirSync(webDir, { recursive: true });

    for (const f of FACES) {
        writeFileSync(join(webDir, f), `split-${feature}-${f}`);
    }

    const source = 'registry+https://github.com/rust-lang/crates.io-index';
    writeFileSync(
        join(dir, 'Cargo.lock'),
        `[[package]]\nname = "wasm-bindgen"\nversion = "0.2.129"\n\n[[package]]\nname = "rune-ui-text-fonts"\nversion = "0.1.0"\nsource = "${source}"\n`,
    );
    writeFileSync(join(dir, 'Cargo.toml'), '[package]\nname = "demo"\nversion = "0.1.0"\n');

    const demoId = 'path+file:///demo#0.1.0';
    const textId = `${source}#rune-ui-text-fonts@0.1.0`;
    const baseMeta = JSON.stringify({
        workspace_root: dir,
        target_directory: target,
        packages: [{
            name: 'demo',
            manifest_path: join(dir, 'Cargo.toml'),
            dependencies: [],
            targets: [{ name: 'demo', kind: ['cdylib'], crate_types: ['cdylib'] }],
        }],
    });
    const fullMetaPath = join(dir, 'full-meta.json');
    writeFileSync(fullMetaPath, JSON.stringify({
        workspace_root: dir,
        target_directory: target,
        workspace_members: [demoId],
        packages: [
            {
                id: demoId,
                name: 'demo',
                source: null,
                manifest_path: join(dir, 'Cargo.toml'),
                dependencies: [],
                targets: [{ name: 'demo', kind: ['cdylib'], crate_types: ['cdylib'] }],
            },
            {
                id: textId,
                name: 'rune-ui-text-fonts',
                source,
                manifest_path: join(vendorPkgDir, 'Cargo.toml'),
                dependencies: [],
                targets: [{ name: 'rune_ui_text_fonts', kind: ['lib'], crate_types: ['lib'] }],
            },
        ],
        resolve: {
            nodes: [
                { id: demoId, features: [], deps: [{ pkg: textId, dep_kinds: [{ kind: null }] }] },
                { id: textId, features: [feature], deps: [] },
            ],
        },
    }));

    const cargoPath = join(bin, 'cargo');
    writeFileSync(cargoPath, `#!/usr/bin/env bash
set -euo pipefail
if [[ "\${1:-}" == "metadata" && " $* " == *" --filter-platform "* ]]; then
    cat "${toPosix(fullMetaPath)}"
    exit 0
fi
if [[ "\${1:-}" == "metadata" ]]; then
    cat <<'JSON'
${baseMeta}
JSON
    exit 0
fi
if [[ "\${1:-}" == "build" ]]; then
    artifact_dir="${toPosix(target)}/wasm32-unknown-unknown/release"
    mkdir -p "$artifact_dir"
    printf '\\0asm\\1\\0\\0\\0' > "$artifact_dir/demo.wasm"
    : > "$artifact_dir/demo.d"
    exit 0
fi
echo "unexpected cargo args: $*" >&2
exit 1
`);
    chmodSync(cargoPath, 0o755);

    const bindgenPath = join(bin, 'wasm-bindgen');
    writeFileSync(bindgenPath, `#!/usr/bin/env bash
set -euo pipefail
if [[ "\${1:-}" == "--version" ]]; then echo "wasm-bindgen 0.2.129"; exit 0; fi
out_dir=; out_name=
while (($#)); do
    case "$1" in
        --out-dir) out_dir=$2; shift 2 ;;
        --out-name) out_name=$2; shift 2 ;;
        *) shift ;;
    esac
done
mkdir -p "$out_dir"
printf 'export default async function init() {}\\n' > "$out_dir/\${out_name}.js"
printf '\\0asm\\1\\0\\0\\0' > "$out_dir/\${out_name}_bg.wasm"
`);
    chmodSync(bindgenPath, 0o755);

    return { dir, out, env: { ...process.env, CARGO: cargoPath, PATH: `${bin}${delimiter}${process.env.PATH ?? ''}` } };
}

test('copy_inter_faces copies full web Inter faces for embedded-sans and skips them for embedded-mono', () => {
    for (const [feature, expectCopies] of [['embedded-sans', true], ['embedded-mono', false]]) {
        const ws = makeStubWorkspace(feature);
        try {
            execFileSync('bash', [SCRIPT, 'demo', '--no-default-features', '--features', feature, '--no-html', '--out', ws.out], {
                cwd: ws.dir,
                env: ws.env,
            });
            for (const f of FACES) {
                if (expectCopies) {
                    assert.equal(readFileSync(join(ws.out, f), 'utf8'), `split-${feature}-${f}`, feature);
                } else {
                    assert.equal(existsSync(join(ws.out, f)), false, `${feature} must not copy ${f}`);
                }
            }
        } finally {
            rmSync(ws.dir, { recursive: true, force: true });
        }
    }
});