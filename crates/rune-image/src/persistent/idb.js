const STORE = 'entries';
const DB_VERSION = 1;
const openPromises = new Map();
const disabled = new Set();
let lastLru = 0;

function nextLru() {
    lastLru = Math.max(lastLru + 1, Date.now() * 1024);
    return lastLru;
}

function getIdbFactory() {
    try {
        return globalThis.indexedDB || null;
    } catch {
        return null;
    }
}

function openDb(dbName) {
    if (disabled.has(dbName)) return Promise.resolve(null);
    const existing = openPromises.get(dbName);
    if (existing) return existing;
    const factory = getIdbFactory();
    if (!factory) {
        disabled.add(dbName);
        return Promise.resolve(null);
    }
    const p = new Promise((resolve) => {
        let req;
        try {
            req = factory.open(dbName, DB_VERSION);
        } catch {
            disabled.add(dbName);
            openPromises.delete(dbName);
            resolve(null);
            return;
        }
        req.onupgradeneeded = () => {
            try {
                const db = req.result;
                if (!db.objectStoreNames.contains(STORE)) {
                    const store = db.createObjectStore(STORE, { keyPath: 'key' });
                    store.createIndex('by_lru', 'lru', { unique: false });
                }
            } catch {
                disabled.add(dbName);
            }
        };
        req.onsuccess = () => {
            const db = req.result;
            db.onversionchange = () => {
                try { db.close(); } catch {}
                openPromises.delete(dbName);
            };
            db.onclose = () => openPromises.delete(dbName);
            resolve(db);
        };
        req.onerror = () => {
            disabled.add(dbName);
            openPromises.delete(dbName);
            resolve(null);
        };
        req.onblocked = () => {
            openPromises.delete(dbName);
            resolve(null);
        };
    });
    openPromises.set(dbName, p);
    return p;
}

export async function idbGet(dbName, keyHex) {
    const db = await openDb(dbName);
    if (!db) return null;
    return new Promise((resolve) => {
        let result = null;
        let settled = false;
        const finish = (value) => {
            if (!settled) {
                settled = true;
                resolve(value);
            }
        };
        try {
            const tx = db.transaction(STORE, 'readwrite');
            const store = tx.objectStore(STORE);
            const req = store.get(keyHex);
            req.onsuccess = () => {
                const rec = req.result;
                if (!rec || !(rec.blob instanceof Uint8Array)) {
                    return;
                }
                result = rec.blob;
                try {
                    const putReq = store.put({
                        key: keyHex,
                        blob: rec.blob,
                        size: typeof rec.size === 'number' ? rec.size : rec.blob.byteLength,
                        lru: nextLru(),
                    });
                    putReq.onerror = () => {};
                } catch {}
            };
            req.onerror = () => finish(null);
            tx.oncomplete = () => finish(result);
            tx.onerror = () => finish(result);
            tx.onabort = () => finish(result);
        } catch {
            finish(null);
        }
    });
}

export async function idbPut(dbName, keyHex, bytes, payloadBytes, maxBytes, maxEntries) {
    const copy = bytes instanceof Uint8Array ? new Uint8Array(bytes) : null;
    if (!copy) return false;
    const db = await openDb(dbName);
    if (!db) return false;
    return new Promise((resolve) => {
        try {
            const tx = db.transaction(STORE, 'readwrite');
            const store = tx.objectStore(STORE);
            store.put({ key: keyHex, blob: copy, size: payloadBytes, lru: nextLru() });
            const idx = store.index('by_lru');
            const list = [];
            let total = 0;
            const scan = idx.openCursor();
            scan.onsuccess = () => {
                const cur = scan.result;
                if (cur) {
                    const v = cur.value;
                    const sz = typeof v.size === 'number' ? v.size : 0;
                    list.push({ key: v.key, size: sz });
                    total += sz;
                    cur.continue();
                    return;
                }
                let count = list.length;
                for (let i = 0; i < list.length && (count > maxEntries || total > maxBytes); i += 1) {
                    if (list[i].key === keyHex) continue;
                    store.delete(list[i].key);
                    total -= list[i].size;
                    count -= 1;
                }
            };
            tx.oncomplete = () => resolve(true);
            tx.onerror = () => {
                if (tx.error && (tx.error.name === 'SecurityError' || tx.error.name === 'InvalidStateError')) {
                    disabled.add(dbName);
                }
                resolve(false);
            };
            tx.onabort = () => resolve(false);
        } catch {
            disabled.add(dbName);
            resolve(false);
        }
    });
}

export async function idbDelete(dbName, keyHex) {
    const db = await openDb(dbName);
    if (!db) return null;
    return new Promise((resolve) => {
        try {
            const tx = db.transaction(STORE, 'readwrite');
            const store = tx.objectStore(STORE);
            let existed = false;
            const check = store.getKey(keyHex);
            check.onsuccess = () => {
                if (check.result !== undefined) {
                    existed = true;
                    store.delete(keyHex);
                }
            };
            tx.oncomplete = () => resolve(existed);
            tx.onerror = () => resolve(null);
            tx.onabort = () => resolve(null);
        } catch {
            resolve(null);
        }
    });
}

export async function idbClear(dbName) {
    const db = await openDb(dbName);
    if (!db) return false;
    return new Promise((resolve) => {
        try {
            const tx = db.transaction(STORE, 'readwrite');
            tx.objectStore(STORE).clear();
            tx.oncomplete = () => resolve(true);
            tx.onerror = () => resolve(false);
            tx.onabort = () => resolve(false);
        } catch {
            resolve(false);
        }
    });
}
