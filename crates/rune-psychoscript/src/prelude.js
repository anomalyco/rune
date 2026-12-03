// Runs once in every VM before user code executes.
// Captures JS intrinsics at bootstrap, installs global `task` and `console`, and returns helpers
// for signals and async Promises.
return (function(host) {
  const PromiseCtor = Promise;
  const TypeErrorCtor = TypeError;
  const createObj = Object.create;
  const call = Function.prototype.call;
  const bind = Function.prototype.bind;
  const fnApply = bind.call(call, Function.prototype.apply);
  const arrIndexOf = bind.call(call, Array.prototype.indexOf);
  const arrSplice = bind.call(call, Array.prototype.splice);
  const arrPush = bind.call(call, Array.prototype.push);
  const arrSlice = bind.call(call, Array.prototype.slice);
  const promiseThen = bind.call(call, PromiseCtor.prototype.then);
  const resolvedPromise = PromiseCtor.resolve();

  function reportTaskError(err) {
    if (err && typeof err === "object") {
      if (typeof err.stack === "string" && err.stack.length > 0) {
        host.reportError(err.stack);
        return;
      }
      if (typeof err.message === "string") {
        host.reportError(err.name ? (err.name + ": " + err.message) : err.message);
        return;
      }
    }
    host.reportError(err);
  }

  function runCatching(fn, args) {
    try {
      const res = fnApply(fn, undefined, args);
      if (res && typeof res === "object" && typeof res.then === "function") {
        res.then(undefined, reportTaskError);
      }
      return res;
    } catch (err) {
      reportTaskError(err);
      return undefined;
    }
  }

  let activeSpawn = null;

  function removeItem(list, item) {
    const idx = arrIndexOf(list, item);
    if (idx >= 0) arrSplice(list, idx, 1);
  }

  // Propagates `owner` across `await` boundaries via ECMA-262 FIFO microtask ordering:
  // the microtask queued before `settle(val)` restores `activeSpawn = owner` for the resumed
  // `async` body, and the one queued after resets it to `null`.
  function settleForOwner(owner, settle, val) {
    if (owner) {
      if (owner.cancelled) return;
      promiseThen(resolvedPromise, function() { activeSpawn = owner; });
      settle(val);
      promiseThen(resolvedPromise, function() { activeSpawn = null; });
    } else {
      settle(val);
    }
  }

  function makeTaskHandle(id, state) {
    return {
      __id: id,
      cancel() {
        if (state.cancelled) return;
        state.cancelled = true;
        if (id > 0) host.cancel(id);
        for (let i = 0; i < state.pending.length; i++) {
          host.cancel(state.pending[i]);
        }
        state.pending.length = 0;
        for (let i = 0; i < state.waiters.length; i++) {
          state.waiters[i].remove();
        }
        state.waiters.length = 0;
      },
      get cancelled() {
        return state.cancelled;
      },
    };
  }

  const task = {
    spawn(fn, ...args) {
      if (typeof fn !== "function") {
        throw new TypeErrorCtor("task.spawn needs a function");
      }
      const state = { cancelled: false, pending: [], waiters: [] };
      const prev = activeSpawn;
      activeSpawn = state;
      let res;
      try {
        res = runCatching(fn, args);
      } finally {
        activeSpawn = prev;
      }
      if (res && typeof res === "object" && typeof res.then === "function") {
        const finish = function() {
          state.pending.length = 0;
          state.waiters.length = 0;
        };
        res.then(finish, finish);
      }
      return makeTaskHandle(0, state);
    },
    defer(fn, ...args) {
      if (typeof fn !== "function") {
        throw new TypeErrorCtor("task.defer needs a function");
      }
      const state = { cancelled: false, pending: [], waiters: [] };
      const parent = activeSpawn;
      let id = 0;
      id = host.defer(function() {
        if (parent) removeItem(parent.pending, id);
        if (state.cancelled || (parent && parent.cancelled)) return;
        const prev = activeSpawn;
        activeSpawn = state;
        try {
          runCatching(fn, args);
        } finally {
          activeSpawn = prev;
        }
      });
      if (parent) {
        if (parent.cancelled) {
          host.cancel(id);
        } else {
          arrPush(parent.pending, id);
        }
      }
      return makeTaskHandle(id, state);
    },
    delay(seconds, fn, ...args) {
      if (typeof fn !== "function") {
        throw new TypeErrorCtor("task.delay needs a function");
      }
      const s = typeof seconds === "number" && seconds > 0 ? seconds : 0;
      const state = { cancelled: false, pending: [], waiters: [] };
      const parent = activeSpawn;
      let id = 0;
      id = host.delay(s, function() {
        if (parent) removeItem(parent.pending, id);
        if (state.cancelled || (parent && parent.cancelled)) return;
        const prev = activeSpawn;
        activeSpawn = state;
        try {
          runCatching(fn, args);
        } finally {
          activeSpawn = prev;
        }
      });
      if (parent) {
        if (parent.cancelled) {
          host.cancel(id);
        } else {
          arrPush(parent.pending, id);
        }
      }
      return makeTaskHandle(id, state);
    },
    wait(seconds) {
      const s = typeof seconds === "number" && seconds > 0 ? seconds : 0;
      const owner = activeSpawn;
      return new PromiseCtor(function(resolve) {
        if (owner && owner.cancelled) return;
        let id = 0;
        id = host.wait(s, function(elapsed) {
          if (owner) {
            removeItem(owner.pending, id);
            if (owner.cancelled) return;
          }
          settleForOwner(owner, resolve, elapsed);
        });
        if (owner) {
          if (owner.cancelled) {
            host.cancel(id);
          } else {
            arrPush(owner.pending, id);
          }
        }
      });
    },
    cancel(handle) {
      if (handle && typeof handle === "object") {
        if (typeof handle.cancel === "function") {
          handle.cancel();
        } else if (typeof handle.__id === "number" && handle.__id > 0) {
          host.cancel(handle.__id);
        }
      } else if (typeof handle === "number" && handle > 0) {
        host.cancel(handle);
      }
    },
  };

  function makeSignal(withFire) {
    let list = [];
    let waiting = [];
    let version = 0;

    function addConn(fn, once) {
      if (typeof fn !== "function") {
        throw new TypeErrorCtor("Connect and Once need a function");
      }
      let connected = true;
      const entry = { fn, once, isConnected: () => connected, disconnect: null };
      const conn = {
        get Connected() { return connected; },
        Disconnect() {
          if (!connected) return;
          connected = false;
          removeItem(list, entry);
        },
      };
      entry.disconnect = conn.Disconnect;
      arrPush(list, entry);
      return conn;
    }

    function fire(...args) {
      version += 1;
      if (list.length > 0) {
        const snap = arrSlice(list);
        for (let i = 0; i < snap.length; i++) {
          const e = snap[i];
          if (e.isConnected()) {
            if (e.once) e.disconnect();
            task.spawn(e.fn, ...args);
          }
        }
      }
      if (waiting.length > 0) {
        const w = waiting;
        waiting = [];
        const payload = args.length <= 1 ? args[0] : args;
        for (let i = 0; i < w.length; i++) {
          const waiter = w[i];
          if (waiter.owner) {
            removeItem(waiter.owner.waiters, waiter);
            if (waiter.owner.cancelled) continue;
          }
          settleForOwner(waiter.owner, waiter.resolve, payload);
        }
      }
    }

    const sig = {
      Connect(fn) { return addConn(fn, false); },
      Once(fn) { return addConn(fn, true); },
      Wait() {
        const owner = activeSpawn;
        return new PromiseCtor(function(resolve) {
          if (owner && owner.cancelled) return;
          const waiter = {
            resolve,
            owner,
            remove() {
              removeItem(waiting, waiter);
            },
          };
          arrPush(waiting, waiter);
          if (owner) {
            arrPush(owner.waiters, waiter);
          }
        });
      },
    };
    if (withFire) {
      sig.Fire = fire;
      sig.Version = function() { return version; };
    }
    return { signal: sig, fire };
  }

  function makeAsync(submit) {
    return function(...args) {
      const owner = activeSpawn;
      return new PromiseCtor(function(resolve, reject) {
        try {
          submit(
            function(val) { settleForOwner(owner, resolve, val); },
            function(err) { settleForOwner(owner, reject, err); },
            args,
          );
        } catch (err) {
          reject(err);
        }
      });
    };
  }

  let nextTimerId = 1;
  const activeTimers = createObj(null);

  function toDelaySeconds(ms) {
    const n = ms === undefined ? 0 : +ms;
    return n > 0 && n < Infinity ? n / 1000 : 0;
  }

  function setTimeoutFn(fn, ms, ...args) {
    if (typeof fn !== "function") {
      throw new TypeErrorCtor("setTimeout needs a function");
    }
    const delaySec = toDelaySeconds(ms);
    const timerId = nextTimerId++;
    const entry = { hostId: 0, cancelled: false };
    activeTimers[timerId] = entry;
    entry.hostId = host.delay(delaySec, function() {
      delete activeTimers[timerId];
      if (entry.cancelled) return;
      runCatching(fn, args);
    });
    return timerId;
  }

  function setIntervalFn(fn, ms, ...args) {
    if (typeof fn !== "function") {
      throw new TypeErrorCtor("setInterval needs a function");
    }
    const delaySec = toDelaySeconds(ms);
    const timerId = nextTimerId++;
    const entry = { hostId: 0, cancelled: false };
    activeTimers[timerId] = entry;
    function tick() {
      entry.hostId = 0;
      if (entry.cancelled) {
        delete activeTimers[timerId];
        return;
      }
      runCatching(fn, args);
      if (!entry.cancelled) {
        entry.hostId = host.delay(delaySec, tick);
      } else {
        delete activeTimers[timerId];
      }
    }
    entry.hostId = host.delay(delaySec, tick);
    return timerId;
  }

  function clearTimerFn(id) {
    if (typeof id !== "number" || !(id > 0)) return;
    const entry = activeTimers[id];
    if (!entry) return;
    entry.cancelled = true;
    delete activeTimers[id];
    if (entry.hostId > 0) {
      const hid = entry.hostId;
      entry.hostId = 0;
      host.cancel(hid);
    }
  }

  const consoleObj = {
    debug(...args) { host.log(0, args); },
    log(...args) { host.log(0, args); },
    info(...args) { host.log(0, args); },
    warn(...args) { host.log(1, args); },
    error(...args) { host.log(2, args); },
  };

  return {
    task,
    console: consoleObj,
    setTimeout: setTimeoutFn,
    clearTimeout: clearTimerFn,
    setInterval: setIntervalFn,
    clearInterval: clearTimerFn,
    signal() { return makeSignal(false); },
    scriptSignal() { return makeSignal(true).signal; },
    asyncFn: makeAsync,
    runTask(fn, args) { return runCatching(fn, args || []); },
  };
});