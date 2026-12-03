// Internal bridge prelude running once per PsychoScript Session.
// Captures all JS intrinsics at bootstrap and keeps the per-VM secret token, pin table,
// and helpers private inside this closure (unreachable from and tamper-proof against plugin code).
void task;
void console;

const runeHost = __rune_host;
const runeEnter = __rune_enter;
const hostTask = task;
const hostConsole = console;

const createObj = Object.create;
const isFrozenObj = Object.isFrozen;
const assignObj = Object.assign;
const freezeObj = Object.freeze;
const jsonStringify = JSON.stringify;
const jsonParse = JSON.parse;
const Uint8ArrayCtor = Uint8Array;
const ErrorCtor = Error;
const StringCtor = String;
const PromiseCtor = Promise;
const call = Function.prototype.call;
const bind = Function.prototype.bind;
const wmGet = bind.call(call, WeakMap.prototype.get);
const wmSet = bind.call(call, WeakMap.prototype.set);
const promiseThen = bind.call(call, PromiseCtor.prototype.then);
const resolvedPromise = PromiseCtor.resolve();

let secret = null;
let initialized = false;
const pins = createObj(null);
let nextPin = 1;
const frozenIds = new WeakMap();
let nextFrozenId = 1;
const globals = createObj(null);

function pin(v) {
  const id = nextPin++;
  pins[id] = v;
  return id;
}

function get(id) {
  return pins[id];
}

function unpin(id) {
  delete pins[id];
}

function wrap(fnId) {
  return function (...args) {
    return runeHost(secret, fnId, this, helpers, args);
  };
}

function bytes(len) {
  return new Uint8ArrayCtor(len);
}

function format(v) {
  if (v instanceof ErrorCtor) {
    return v.stack || (v.name ? v.name + ": " + v.message : v.message) || "Error";
  }
  if (typeof v === "string") return v;
  if (v === undefined) return "undefined";
  if (v === null) return "null";
  if (typeof v === "object") {
    try {
      const s = jsonStringify(v);
      if (s !== undefined) return s;
    } catch (_) {}
  }
  return StringCtor(v);
}

function parseJson(text) {
  return jsonParse(text);
}

function frozenId(v) {
  if (v === null || typeof v !== "object" || !isFrozenObj(v)) return 0;
  let id = wmGet(frozenIds, v);
  if (id === undefined) {
    id = nextFrozenId++;
    wmSet(frozenIds, v, id);
  }
  return id;
}

function isFrozen(v) {
  return v !== null && typeof v === "object" && isFrozenObj(v);
}

function setGlobal(name, value) {
  if (name === "task" && value !== null && typeof value === "object") {
    assignObj(hostTask, value);
    globals.task = hostTask;
    return;
  }
  if (name === "console" && value !== null && typeof value === "object") {
    assignObj(hostConsole, value);
    globals.console = hostConsole;
    return;
  }
  if (typeof globalThis !== "undefined") {
    try {
      globalThis[name] = value;
    } catch (_) {}
  }
  globals[name] = value;
}

function getGlobal(name) {
  if (name in globals) return globals[name];
  if (typeof globalThis !== "undefined" && name in globalThis) {
    return globalThis[name];
  }
  switch (name) {
    case "JSON": return JSON;
    case "Object": return Object;
    case "Array": return Array;
    case "Math": return Math;
    case "Number": return Number;
    case "String": return String;
    case "Boolean": return Boolean;
    case "Symbol": return Symbol;
    case "BigInt": return BigInt;
    case "Date": return Date;
    case "RegExp": return RegExp;
    case "Error": return Error;
    case "TypeError": return TypeError;
    case "RangeError": return RangeError;
    case "SyntaxError": return SyntaxError;
    case "ReferenceError": return ReferenceError;
    case "URIError": return URIError;
    case "Promise": return Promise;
    case "Uint8Array": return Uint8Array;
    case "ArrayBuffer": return ArrayBuffer;
    case "DataView": return DataView;
    case "Map": return Map;
    case "Set": return Set;
    case "WeakMap": return WeakMap;
    case "WeakSet": return WeakSet;
    case "URL": return URL;
    case "URLSearchParams": return URLSearchParams;
    case "Headers": return Headers;
    case "TextEncoder": return TextEncoder;
    case "TextDecoder": return TextDecoder;
    case "console": return hostConsole;
    case "task": return hostTask;
    default: return undefined;
  }
}

const helpers = freezeObj(assignObj(createObj(null), {
  pin,
  get,
  unpin,
  wrap,
  bytes,
  format,
  parseJson,
  frozenId,
  isFrozen,
  setGlobal,
  getGlobal,
}));

return freezeObj(assignObj(createObj(null), {
  __init(tok) {
    if (initialized) return;
    initialized = true;
    secret = tok;
  },
  __enter() {
    return runeEnter(secret, helpers);
  },
  __drain() {
    return promiseThen(resolvedPromise, () =>
      promiseThen(resolvedPromise, () => undefined)
    );
  },
  __unpin(ids) {
    if (!ids) return;
    for (let i = 0; i < ids.length; i++) {
      delete pins[ids[i]];
    }
  },
}));