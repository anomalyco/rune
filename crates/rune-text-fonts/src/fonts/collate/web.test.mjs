import test from 'node:test';
import assert from 'node:assert/strict';

import { compareNames } from './web.js';

function sortIn(language, items) {
    return [...items].sort((a, b) => {
        const c = compareNames(a, b, language);
        assert.ok(c === -1 || c === 0 || c === 1, `expected -1/0/1, got ${c}`);
        return c || (a < b ? -1 : a > b ? 1 : 0);
    });
}

test('turkish collation orders ç, ı/I, i/İ, ş correctly', () => {
    assert.deepEqual(
        sortIn('tr', ['Zemin', 'Çizim', 'Dere', 'Şev', 'Sokak', 'ılık', 'Irmak']),
        ['Çizim', 'Dere', 'ılık', 'Irmak', 'Sokak', 'Şev', 'Zemin'],
    );
    assert.deepEqual(
        sortIn('tr', ['zeytin', 'İz', 'ilik', 'Işık', 'ılık']),
        ['ılık', 'Işık', 'ilik', 'İz', 'zeytin'],
    );
});

test('german, swedish, spanish, french, and english natural orders', () => {
    assert.deepEqual(
        sortIn('de', ['Zebra', 'Öl', 'Ober', 'Arbeit', 'Äpfel', 'apfel']),
        ['apfel', 'Äpfel', 'Arbeit', 'Ober', 'Öl', 'Zebra'],
    );
    assert.deepEqual(
        sortIn('sv', ['Örn', 'Äpple', 'Zebra', 'Ost', 'apple']),
        ['apple', 'Ost', 'Zebra', 'Äpple', 'Örn'],
    );
    assert.deepEqual(
        sortIn('es', ['zapato', 'ñandú', 'nube', 'oso', 'niño']),
        ['niño', 'nube', 'ñandú', 'oso', 'zapato'],
    );
    assert.deepEqual(
        sortIn('fr', ['zèbre', 'école', 'ecole', 'été', 'arbre', 'ça', 'chat']),
        ['arbre', 'ça', 'chat', 'ecole', 'école', 'été', 'zèbre'],
    );
    assert.deepEqual(
        sortIn('en', ['readme.txt', 'README.md', 'file10.rs', 'file2.rs', 'file1.rs', 'File1.rs']),
        ['File1.rs', 'file1.rs', 'file2.rs', 'file10.rs', 'README.md', 'readme.txt'],
    );
});

test('empty language uses default locale and handles empty, width, and NUL strings', () => {
    assert.equal(compareNames('file2', 'file10', ''), -1);
    assert.equal(compareNames('école', 'zebra', ''), -1);
    assert.equal(compareNames('', '', 'en'), 0);
    assert.equal(compareNames('', 'a', 'en'), -1);
    assert.equal(compareNames('ａ', 'a', 'en'), 0);
    assert.equal(compareNames('a\0b', 'a\0c', 'en'), -1);
});

test('malformed language tag returns unavailable sentinel (2)', () => {
    assert.equal(compareNames('a', 'b', 'not_a_valid_bcp47!!!'), 2);
});

test('absent Intl.Collator returns unavailable sentinel (2)', () => {
    const origIntl = globalThis.Intl;
    try {
        Object.defineProperty(globalThis, 'Intl', {
            value: undefined,
            configurable: true,
            writable: true,
        });
        assert.equal(compareNames('a', 'b', 'zz-NOINTL'), 2);
    } finally {
        Object.defineProperty(globalThis, 'Intl', {
            value: origIntl,
            configurable: true,
            writable: true,
        });
    }
});

test('cache eviction handles more than 32 distinct tags cleanly', () => {
    for (let i = 0; i < 40; i++) {
        const tag = `en-x-t${i}`;
        assert.equal(compareNames('file2', 'file10', tag), -1);
    }
});
