// Runs once in every VM before user code executes.
// Captures JS intrinsics at bootstrap, builds global `task`, `console`, and standard JS timers
// (`setTimeout`, `clearTimeout`, `setInterval`, `clearInterval`), and returns helpers for
// signals and async Promises.
return (function(host) {
  const PromiseCtor = Promise;
  const TypeErrorCtor = TypeError;
  const NumberCtor = Number;
  const createObj = Object.create;
  // Disjoint ID namespace from host `Sched` task IDs (which start at 1) so
  // `task.cancel(setTimeout(...))` can never cancel an unrelated `task.*` handle.
  const TIMER_ID_BASE = 0x40000000;
  const MAX_TIMER_MS = 2147483647;
  const call = Function.prototype.call;
  const bind = Function.prototype.bind;
  const fnCall = bind.call(call, Function.prototype.call);
  const fnApply = bind.call(call, Function.prototype.apply);
  const arrIndexOf = bind.call(call, Array.prototype.indexOf);
  const arrSplice = bind.call(call, Array.prototype.splice);
  const arrPush = bind.call(call, Array.prototype.push);
  const arrSlice = bind.call(call, Array.prototype.slice);
  const promiseThen = bind.call(call, PromiseCtor.prototype.then);
  const resolvedPromise = PromiseCtor.resolve();

  function reportTaskError(err) {
    let msg = err;
    try {
      if (err && typeof err === "object") {
        const stack = err.stack;
        if (typeof stack === "string" && stack.length > 0) {
          msg = stack;
        } else {
          const message = err.message;
          if (typeof message === "string") {
            const name = err.name;
            msg = name ? (name + ": " + message) : message;
          }
        }
      }
    } catch (_) {
      // Hostile getter on thrown error object: fall back to host-side formatting.
    }
    host.reportError(msg);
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

  function scheduleChild(fn, args, register) {
    const state = { cancelled: false, pending: [], waiters: [] };
    const parent = activeSpawn;
    let id = 0;
    id = register(function() {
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
      return scheduleChild(fn, args, function(cb) { return host.defer(cb); });
    },
    delay(seconds, fn, ...args) {
      if (typeof fn !== "function") {
        throw new TypeErrorCtor("task.delay needs a function");
      }
      const s = typeof seconds === "number" && seconds > 0 ? seconds : 0;
      return scheduleChild(fn, args, function(cb) { return host.delay(s, cb); });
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
        } else if (typeof handle.__id === "number" && handle.__id > 0 && handle.__id < TIMER_ID_BASE) {
          host.cancel(handle.__id);
        }
      } else if (typeof handle === "number" && handle > 0 && handle < TIMER_ID_BASE) {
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
    return function() {
      const self = this;
      const owner = activeSpawn;
      const args = arguments;
      const argc = args.length;
      return new PromiseCtor(function(resolve, reject) {
        const settle = function(ok, val) {
          settleForOwner(owner, ok ? resolve : reject, val);
        };
        try {
          if (argc === 0) {
            fnCall(submit, self, settle);
          } else if (argc === 1) {
            fnCall(submit, self, settle, args[0]);
          } else if (argc === 2) {
            fnCall(submit, self, settle, args[0], args[1]);
          } else {
            const callArgs = createObj(null);
            callArgs[0] = settle;
            for (let i = 0; i < argc; i++) {
              callArgs[i + 1] = args[i];
            }
            callArgs.length = argc + 1;
            fnApply(submit, self, callArgs);
          }
        } catch (err) {
          reject(err);
        }
      });
    };
  }

  let nextTimerId = TIMER_ID_BASE;
  const activeTimers = createObj(null);

  function toDelaySeconds(ms) {
    const n = ms === undefined ? 0 : +ms;
    return n > 0 && n <= MAX_TIMER_MS ? n / 1000 : 0;
  }

  function setTimeoutFn(fn, ms, ...args) {
    if (typeof fn !== "function") {
      throw new TypeErrorCtor("setTimeout needs a function");
    }
    const delaySec = toDelaySeconds(ms);
    const timerId = nextTimerId++;
    const entry = { hostId: 0, cancelled: false };
    const hid = host.delay(delaySec, function() {
      delete activeTimers[timerId];
      if (entry.cancelled) return;
      runCatching(fn, args);
    });
    if (hid > 0) {
      entry.hostId = hid;
      activeTimers[timerId] = entry;
    }
    return timerId;
  }

  function setIntervalFn(fn, ms, ...args) {
    if (typeof fn !== "function") {
      throw new TypeErrorCtor("setInterval needs a function");
    }
    const delaySec = toDelaySeconds(ms);
    const timerId = nextTimerId++;
    const entry = { hostId: 0, cancelled: false };
    function tick() {
      entry.hostId = 0;
      if (entry.cancelled) {
        delete activeTimers[timerId];
        return;
      }
      try {
        runCatching(fn, args);
      } finally {
        if (!entry.cancelled) {
          const hid = host.delay(delaySec, tick);
          if (hid > 0) {
            entry.hostId = hid;
          } else {
            entry.cancelled = true;
            delete activeTimers[timerId];
          }
        } else {
          delete activeTimers[timerId];
        }
      }
    }
    const hid = host.delay(delaySec, tick);
    if (hid > 0) {
      entry.hostId = hid;
      activeTimers[timerId] = entry;
    }
    return timerId;
  }

  function clearTimerFn(id) {
    let n;
    try {
      n = typeof id === "number" ? id : NumberCtor(id);
    } catch (_) {
      return;
    }
    if (!(n >= TIMER_ID_BASE)) return;
    const entry = activeTimers[n];
    if (!entry) return;
    entry.cancelled = true;
    delete activeTimers[n];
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
    runTask(fn, ...args) { return runCatching(fn, args); },
  };
});
