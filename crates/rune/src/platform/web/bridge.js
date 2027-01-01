// Browser text services and semantic DOM accessibility mirror.
const coarse = () => matchMedia('(pointer: coarse)').matches;
const MAX_TOUCH_TIMESTAMPS = 256;
const TOUCH_RING_MASK = MAX_TOUCH_TIMESTAMPS - 1;
// 10 W3C Pointer Events Level 3 telemetry lanes + raw pointerId + timeStamp + phase code.
const TOUCH_SAMPLE_STRIDE = 13;
const TOUCH_PHASE_ANY = 0;
const TOUCH_PHASE_DOWN = 1;
const TOUCH_PHASE_MOVE = 2;
const TOUCH_PHASE_UP = 3;
const TOUCH_PHASE_CANCEL = 4;
const MAX_WHEEL_META = 64;
const WHEEL_META_DELTA_EPS = 0.05;
const GESTURE_PHASE_BEGAN = 0;
const GESTURE_PHASE_CHANGED = 1;
const GESTURE_PHASE_ENDED = 2;
const GESTURE_INACTIVITY_MS = 1500;
// Zero-extends signed 32-bit DOM PointerEvent.pointerId (matching Rust `raw as u32 as u64`).
const normalizePointerId = (rawId) => (typeof rawId === 'number' && Number.isFinite(rawId) ? (rawId >>> 0) : Number.NaN);
// Matches `KeyPlatform::from_browser_platform` (`crates/rune-core/src/keys.rs`): prefers
// `navigator.userAgentData.platform` (skipping empty or case-insensitive "unknown"), falling back
// to `navigator.platform`.
export function isMac(nav = globalThis.navigator) {
    const uad = typeof nav?.userAgentData?.platform === 'string' ? nav.userAgentData.platform.trim() : '';
    const raw = (uad && uad.toLowerCase() !== 'unknown')
        ? uad
        : (typeof nav?.platform === 'string' ? nav.platform.trim() : '');
    return /^(?:mac|iphone|ipad|ipod|ios)/i.test(raw);
}

// Measures one browser-default CSS line (`font-size: medium; line-height: normal`) in CSS pixels
// so `WheelEvent.DOM_DELTA_LINE` (e.g. Firefox's `deltaY = 3` per notch) matches a normal page's
// scroll distance rather than 40 px/line. `all:initial` isolates the probe from author resets
// (`font-size: 0`, `62.5%`, padding, zoom, writing-mode) while respecting the user's browser
// default font size. Never throws: returns `NaN` when layout measurement is unavailable or fails
// so Rust falls back to 20 CSS px instead of trapping across the wasm-bindgen boundary.
export function wheelLineHeight(doc) {
    let root = null;
    let probe = null;
    try {
        const targetDoc = doc === undefined ? globalThis.document : doc;
        root = targetDoc?.body ?? targetDoc?.documentElement ?? null;
        if (!root || typeof targetDoc?.createElement !== 'function' || typeof root.appendChild !== 'function') {
            return Number.NaN;
        }
        probe = targetDoc.createElement('div');
        probe.setAttribute?.('aria-hidden', 'true');
        probe.style.cssText = 'all:initial;display:block;position:fixed;left:-9999px;top:0;visibility:hidden;pointer-events:none;white-space:pre;font-size:medium;line-height:normal;';
        probe.textContent = 'Hg';
        root.appendChild(probe);
        const rectH = probe.getBoundingClientRect?.()?.height;
        if (typeof rectH === 'number' && Number.isFinite(rectH) && rectH > 0) return rectH;
        const offH = probe.offsetHeight;
        if (typeof offH === 'number' && Number.isFinite(offH) && offH > 0) return offH;
        return Number.NaN;
    } catch {
        return Number.NaN;
    } finally {
        if (probe) {
            try {
                if (typeof probe.remove === 'function') probe.remove();
                else if (probe.parentNode && typeof probe.parentNode.removeChild === 'function') probe.parentNode.removeChild(probe);
                else if (root && typeof root.removeChild === 'function') root.removeChild(probe);
            } catch {}
        }
    }
}

// Encodes `navigator.userAgentData.platform`, `navigator.platform`, `navigator.userAgent`, and
// `navigator.userAgentData.mobile` separated by ASCII Unit Separator (`\x1f`) so Rust's
// `web_math::web_autoscroll_enabled_from_hint` is the single classifier across JS and Rust.
export function navigatorPlatformHint(nav = globalThis.navigator) {
    if (!nav) return '\x1f\x1f\x1f0';
    const clean = v => (typeof v === 'string' ? v.replace(/\x1f/g, ' ') : '');
    const uad = clean(nav.userAgentData?.platform);
    const plat = clean(nav.platform);
    const ua = clean(nav.userAgent);
    const mobile = nav.userAgentData?.mobile === true ? '1' : '0';
    return `${uad}\x1f${plat}\x1f${ua}\x1f${mobile}`;
}

// Detects platforms whose browser dispatches touch `contextmenu` while the finger is still down
// (Android, ChromeOS, Linux). Excludes Windows (Chrome defers touch contextmenu until finger lift
// via context_menu_on_mouse_up), iOS/iPadOS (WebKit never fires touch contextmenu, including
// iPadOS desktop mode where platform is MacIntel with maxTouchPoints > 1), and macOS.
export function supportsLiveTouchContextMenu(nav = globalThis.navigator) {
    if (!nav) return false;
    const uad = (nav.userAgentData?.platform ?? '').toLowerCase();
    const plat = (nav.platform ?? '').toLowerCase();
    const ua = (nav.userAgent ?? '').toLowerCase();
    const maxTouch = typeof nav.maxTouchPoints === 'number' ? nav.maxTouchPoints : 0;

    if (uad.includes('win') || uad.includes('mac') || uad.includes('ios')) return false;
    if (plat.includes('win') || plat.includes('mac') || /iphone|ipad|ipod/.test(plat)) return false;
    if (/windows|iphone|ipad|ipod|macintosh|mac os x/.test(ua)) return false;
    if (plat === 'macintel' && maxTouch > 1) return false;

    if (uad.includes('android') || uad.includes('chrome os') || uad.includes('chromeos') || uad.includes('linux')) return true;
    if (plat.includes('linux') || plat.includes('android')) return true;
    return /android|cros|linux/.test(ua);
}
const high = n => n >= 0xd800 && n <= 0xdbff;
const low = n => n >= 0xdc00 && n <= 0xdfff;
function boundary(text, at, forward) {
    if (at > 0 && at < text.length && high(text.charCodeAt(at - 1)) && low(text.charCodeAt(at))) at += forward ? 1 : -1;
    return at;
}

function clearPreeditState(h) {
    h.compRange = null;
    h.preeditDomValue = null;
    h.preeditSel = null;
}

function clearImeHardResetPending(h) {
    h.imeHardResetPending = false;
    if (h.imeHardResetTimer) {
        clearTimeout(h.imeHardResetTimer);
        h.imeHardResetTimer = 0;
    }
}

function clearImeHardReset(h) {
    h.imeHardResetGen = 0;
    clearImeHardResetPending(h);
}

function armImeHardReset(h) {
    clearImeHardReset(h);
    h.imeHardResetGen = h.syncGen;
    h.imeHardResetPending = true;
    if (typeof setTimeout === 'function') {
        let timer = 0;
        timer = setTimeout(() => {
            if (!h.disposed && timer && h.imeHardResetTimer === timer) {
                h.imeHardResetTimer = 0;
                h.imeHardResetPending = false;
            }
        }, 0);
        h.imeHardResetTimer = timer;
    }
}

function replacement(
    old, next, composition, caret, clampSel, allowEqual = false,
    selStart = caret, selEnd = caret, compRange = null,
) {
    // Do not trim common prefix/suffix inside a replaced clamped selection (e.g. selecting all of
    // `"a".repeat(20_000)` and typing `"a"`, or genuinely committing/inserting the exact mirrored
    // slice when `allowEqual` is set), which would otherwise shrink past the clamped edge.
    let maxStart = old.length, minEnd = 0;
    if (clampSel && (old !== next || allowEqual)) {
        const cs = boundary(old, Math.max(0, Math.min(old.length, clampSel[0])), false);
        const ce = boundary(old, Math.max(cs, Math.min(old.length, clampSel[1])), true);
        const tail = old.length - ce;
        if (cs < ce && next.length >= cs + tail
            && next.slice(0, cs) === old.slice(0, cs)
            && (tail === 0 || next.slice(next.length - tail) === old.slice(ce))) {
            maxStart = cs;
            minEnd = ce;
        }
    }
    let start = 0;
    while (start < maxStart && start < next.length && old[start] === next[start]) start++;
    const rawPrefix = start;
    start = boundary(old, start, false);
    let end = old.length, nextEnd = next.length;
    while (end > Math.max(start, minEnd) && nextEnd > start && old[end - 1] === next[nextEnd - 1]) { end--; nextEnd--; }
    const adjusted = boundary(old, end, true) - end;
    end += adjusted; nextEnd += adjusted;
    if (composition) {
        const len = composition.length;
        const delta = old.length - next.length;
        let matched = false;
        if (compRange && compRange[0] >= 0 && compRange[0] <= compRange[1] && compRange[1] <= old.length
            && compRange[0] <= maxStart && compRange[1] >= minEnd
            && compRange[0] + len - compRange[1] === -delta
            && (old !== next || compRange[1] > compRange[0])
            && compRange[0] <= selStart && selEnd <= compRange[0] + len
            && next.slice(compRange[0], compRange[0] + len) === composition
            && old.slice(0, compRange[0]) === next.slice(0, compRange[0])
            && old.slice(compRange[1]) === next.slice(compRange[0] + len)) {
            start = compRange[0];
            end = compRange[1];
            nextEnd = compRange[0] + len;
            matched = true;
        } else if (len + delta >= 0 && (old !== next || (!clampSel && len > 0))) {
            let lo, hi;
            if (old !== next) {
                let rawSuffix = 0;
                const maxSuffix = Math.min(old.length - minEnd, next.length);
                while (rawSuffix < maxSuffix && old[old.length - 1 - rawSuffix] === next[next.length - 1 - rawSuffix]) rawSuffix++;
                lo = Math.max(0, selEnd - len, next.length - rawSuffix - len);
                hi = Math.min(selStart, rawPrefix, next.length - len);
            } else {
                lo = Math.max(0, selEnd - len);
                hi = Math.min(selStart, next.length - len);
            }
            const pref = compRange ? compRange[0] : caret - len;
            let best = -1, bestDist = Infinity;
            for (let from = lo; from <= hi; from++) {
                const to = from + len + delta;
                if (from <= maxStart && to >= minEnd
                    && boundary(old, from, false) === from && boundary(old, to, true) === to
                    && next.slice(from, from + len) === composition) {
                    const dist = Math.abs(from - pref);
                    if (dist < bestDist) { best = from; bestDist = dist; }
                }
            }
            if (best >= 0) {
                start = best;
                end = best + len + delta;
                nextEnd = best + len;
                matched = true;
            }
        }
        if (!matched && caret >= len && next.slice(caret - len, caret) === composition) {
            const from = caret - len;
            const to = caret + delta;
            if (from <= to && to <= old.length) {
                if (old === next && !allowEqual) { start = from; end = to; nextEnd = caret; }
                else { start = Math.min(start, from); end = Math.max(end, to); nextEnd = end - delta; }
            }
        }
    }
    // Anchor no-op diffs at the caret rather than old.length so empty mid-field preedits do not
    // report EOF before the browser writes composing text or after clearing it.
    if (old === next && start === end && start === old.length) {
        start = end = nextEnd = boundary(old, Math.max(0, Math.min(old.length, caret)), false);
    }
    return { start, end, text: next.slice(start, nextEnd) };
}

// HTML <textarea> normalizes CRLF and lone CR to LF in its API value. Track the normalized mirror
// and the raw UTF-16 offsets of each CRLF so diffs leave untouched line breaks intact and offsets
// translate cleanly between DOM coordinates and Rune's text.
function normalizeTextarea(raw) {
    if (!raw.includes('\r')) return { dom: raw, crlfs: null };
    const crlfs = [];
    const dom = raw.replace(/\r\n?/g, (match, offset) => {
        if (match.length === 2) crlfs.push(offset);
        return '\n';
    });
    return { dom, crlfs: crlfs.length ? crlfs : null };
}

function rawToDom(offset, crlfs) {
    if (!crlfs) return offset;
    let lo = 0, hi = crlfs.length;
    while (lo < hi) {
        const mid = (lo + hi) >> 1;
        if (crlfs[mid] < offset) lo = mid + 1;
        else hi = mid;
    }
    return offset - lo;
}

function domToRaw(offset, crlfs) {
    if (!crlfs) return offset;
    let lo = 0, hi = crlfs.length;
    while (lo < hi) {
        const mid = (lo + hi) >> 1;
        if (crlfs[mid] - mid < offset) lo = mid + 1;
        else hi = mid;
    }
    return offset + lo;
}

function isPrimaryShortcut(event, mac = isMac()) {
    if (event.getModifierState?.('AltGraph')) return false;
    return mac ? (event.metaKey && !event.ctrlKey) : (event.ctrlKey && !event.metaKey);
}

function isPlainCopyChord(event) {
    return isPrimaryShortcut(event) && !event.shiftKey && !event.altKey && event.key.toLowerCase() === 'c';
}

function isPasteKeyV(event) {
    const key = typeof event.key === 'string' ? event.key : '';
    return key.toLowerCase() === 'v' || (!/^[a-z]$/i.test(key) && event.code === 'KeyV');
}

// Matches `rune_core::keys::KeyEvent::edit_command_on` so canvas/a11y capture never swallows
// app shortcuts (macOS Ctrl+V / Shift+Insert, non-macOS Meta+V, or Ctrl/Cmd+Shift+V).
function isPrimaryPasteChord(event, mac = isMac()) {
    if (event.getModifierState?.('AltGraph')) return false;
    if (isPrimaryShortcut(event, mac) && !event.altKey && !event.shiftKey) return isPasteKeyV(event);
    return !mac && !!event.shiftKey && !event.ctrlKey && !event.metaKey && !event.altKey && event.key === 'Insert';
}

// Broader match for hidden fields, mirror textboxes, and middle-paste clearing so native
// Ctrl/Cmd+Shift+V (paste plain text) and existing app-IME tests keep working inside fields.
function isPasteKeyChord(event) {
    if (event.getModifierState?.('AltGraph')) return false;
    if (Boolean(event.metaKey) !== Boolean(event.ctrlKey) && !event.altKey) return isPasteKeyV(event);
    return !!event.shiftKey && !event.ctrlKey && !event.metaKey && !event.altKey && event.key === 'Insert';
}

function browserShortcut(event, inField = false) {
    if (event.key === 'F5' || event.key === 'F12' || BROWSER_NAV_KEYS.includes(event.key)) return true;
    if (!inField && FUNCTION_KEY.test(event.key)) return true;
    if (event.getModifierState?.('AltGraph')) return false;
    const mac = isMac();
    const k = typeof event.key === 'string' ? event.key.toLowerCase() : '';
    const code = event.code ?? '';
    const digit = /^[1-9]$/.test(event.key) || /^Digit[1-9]$/.test(code);
    // Cross-platform tab cycling (Ctrl+Tab, Ctrl+Shift+Tab, Ctrl+PageUp/PageDown).
    if (event.ctrlKey && !event.metaKey && !event.altKey
        && (event.key === 'Tab' || event.key === 'PageUp' || event.key === 'PageDown')) {
        return !appWindow();
    }
    // Non-macOS Alt browser shortcuts: Alt+Left/Right/Home navigation, and outside text fields
    // Alt+D (address bar) and Alt+1..9 (Firefox tab switching).
    if (!mac && event.altKey && !event.ctrlKey && !event.metaKey && !event.shiftKey) {
        if (event.key === 'ArrowLeft' || event.key === 'ArrowRight' || event.key === 'Home') return true;
        if (!inField && (k === 'd' || digit)) return true;
        return false;
    }
    if (!isPrimaryShortcut(event, mac)) return false;
    // With Alt/Option only DevTools and macOS Downloads / tab-switching chords are the browser's:
    // Ctrl+Alt+W and the like stay the app's. On macOS Option+I/J/U/C/L can produce Dead or
    // accented glyphs in `event.key`, so fall back to `event.code`.
    if (event.altKey) {
        if (['i', 'j', 'u'].includes(k)) return true;
        if (mac) {
            if (k === 'c' || k === 'l') return true;
            if ((event.key === 'ArrowLeft' || event.key === 'ArrowRight') && !appWindow()) return true;
            if (!/^[a-z]$/i.test(event.key) && ['KeyI', 'KeyJ', 'KeyU', 'KeyC', 'KeyL'].includes(code)) return true;
        }
        return false;
    }
    // Shift chords: DevTools (Ctrl+Shift+I/J/C off macOS, Cmd+Shift+C on macOS), bookmarks/downloads
    // (Shift+B/O/J), hard reload / find previous / zoom in, and tab/window management (including
    // Shift+A tab search) outside PWAs.
    if (event.shiftKey) {
        if (k === 'c' || (!mac && ['i', 'j'].includes(k))) return true;
        if (['b', 'o', 'j'].includes(k)) return true;
        if (['a', 't', 'w', 'n'].includes(k)) return !appWindow();
        return ['r', 'g', '=', '+'].includes(k);
    }
    // An installed app's window gives the page every key first (Chromium: "In Apps mode, no keys
    // are reserved"), and closes itself on a Ctrl+W the page lets through: there the tab, window
    // and new-session keys are the app's, as in its desktop build.
    if (['t', 'w', 'n'].includes(k) || digit) return !appWindow();
    // Outside focused text fields, leave copy ('c') un-prevented so the browser fires its
    // synchronous `copy` event for read-only `El::selectable` selections. Inside a focused text
    // field, plain Cmd/Ctrl+C is a text-editing command handled by Rune.
    if (k === 'c') return !inField;
    if (['r', 'l', 'f', 'g', '=', '+', '-', '0', 'p', 's', 'd', 'o', 'j', 'h'].includes(k)) return true;
    if (mac) {
        if (['[', ']', 'y', ',', 'm', 'q'].includes(k)) return true;
        if (!inField && (event.key === 'ArrowLeft' || event.key === 'ArrowRight')) return true;
        return false;
    }
    return !inField && ['u', 'b'].includes(k);
}

function shouldPreventKeydown(event, inField, used, copyText) {
    if (!browserShortcut(event, inField)) return true;
    if (!inField && copyText && isPlainCopyChord(event)) return false;
    return Boolean(used);
}

// On macOS, calling `preventDefault()` on an unhandled Control chord inside a focused text field
// stops browsers such as Firefox from calling `[NSTextInputContext handleEvent:]`, blocking Cocoa
// `~/Library/KeyBindings/DefaultKeyBinding.dict` bindings (such as `^w` -> `deleteWordBackward:`).
// Defer `preventDefault()` until after Rune runs, then cancel only if Rune consumes the key. Keep
// Rune's built-in `control_binding_on` chords (and navigation, delete, function, media, browser,
// modifier, and dead/IME keys) immediately prevented, and never defer outside an active text field.
function isMacFieldControlChord(event, inField) {
    if (!inField || !isMac()) return false;
    if (!event.ctrlKey || event.metaKey || event.getModifierState?.('AltGraph')) return false;
    const key = typeof event.key === 'string' ? event.key : '';
    if (!key || key === 'Process' || key === 'Dead' || MOD_KEYS.includes(key)) return false;
    if (key === 'Backspace' || key === 'Delete' || FIELD_NAV_KEYS.includes(key)) return false;
    if (FUNCTION_KEY.test(key) || MEDIA_KEYS.includes(key) || BROWSER_NAV_KEYS.includes(key)) return false;
    // Match Rust `web_key` (`crates/rune-runtime-a11y/src/runtime/web/runtime.rs`): keep single
    // non-control ASCII characters (preserving ASCII remaps like Dvorak/Colemak) and fall back to
    // physical `KeyA`–`KeyZ` for single non-ASCII characters.
    if (!event.altKey) {
        const chars = Array.from(key);
        if (chars.length === 1) {
            const cp = chars[0].codePointAt(0);
            if (cp > 0x1f && (cp < 0x7f || cp > 0x9f)) {
                const code = typeof event.code === 'string' ? event.code : '';
                const ch = cp <= 0x7f
                    ? chars[0].toLowerCase()
                    : /^Key[A-Z]$/.test(code) ? code[3].toLowerCase() : '';
                if (MAC_CONTROL_BINDINGS.includes(ch)) return false;
            }
        }
    }
    return true;
}

// On macOS, let Ctrl+(Shift+)ArrowLeft/ArrowRight go straight to a focused, synchronized,
// non-secure, unclamped DOM text proxy so native Cocoa `DefaultKeyBinding.dict` word-movement
// and selection bindings update the proxy via `selectionchange` without Rune first moving the
// caret by a single character.
function isMacFieldControlArrow(event, inField) {
    if (!inField || !isMac()) return false;
    if (!event.ctrlKey || event.metaKey || event.altKey || event.getModifierState?.('AltGraph')) return false;
    return event.key === 'ArrowLeft' || event.key === 'ArrowRight';
}

function appWindow() {
    return navigator.standalone === true
        || matchMedia('(display-mode: standalone), (display-mode: window-controls-overlay), (display-mode: minimal-ui)').matches;
}

// Keys that scroll a page when nothing in Rune has focus.
const SCROLL_KEYS = [' ', 'PageUp', 'PageDown', 'Home', 'End', 'ArrowUp', 'ArrowDown'];
// Function keys Rune parses (`named_key_from_str`: F1–F24).
const FUNCTION_KEY = /^F([1-9]|1\d|2[0-4])$/;
// Hardware media transport keys Rune parses when opted in via `App::media_keys`.
const MEDIA_KEYS = ['MediaPlayPause', 'MediaPlay', 'MediaPause', 'MediaTrackNext', 'MediaTrackPrevious', 'MediaStop', 'MediaFastForward', 'MediaRewind'];
// Dedicated browser/history navigation keys; left un-prevented unless a Rune handler consumes them.
const BROWSER_NAV_KEYS = [
    'BrowserBack',
    'BrowserForward',
    'BrowserHome',
    'BrowserRefresh',
    'BrowserSearch',
    'BrowserFavorites',
    'BrowserStop',
];
// Navigation keys shared between hidden text proxies and automation mirror textboxes.
const FIELD_NAV_KEYS = ['Enter', 'Tab', 'Escape', 'ArrowLeft', 'ArrowRight', 'ArrowUp', 'ArrowDown', 'Home', 'End', 'PageUp', 'PageDown'];
// Built-in macOS Control-letter bindings handled directly by Rune (`KeyEvent::control_binding_on`
// in `crates/rune-core/src/keys.rs`, matching `held & !SHIFT == CTRL`).
const MAC_CONTROL_BINDINGS = ['a', 'b', 'e', 'f', 'p', 'n', 'd', 'h', 'k'];
const MOD_KEYS = ['Shift', 'Control', 'Alt', 'Meta', 'AltGraph', 'Hyper'];

const graphemeSegmenter = typeof Intl?.Segmenter === 'function'
    ? new Intl.Segmenter(undefined, { granularity: 'grapheme' })
    : null;

function isAutofilled(input) {
    if (typeof input?.matches !== 'function') return false;
    for (const selector of [':autofill', ':-webkit-autofill']) {
        try { if (input.matches(selector)) return true; } catch {}
    }
    return false;
}

function moreThanOneGrapheme(text, segmenter) {
    if (!segmenter || !text) return false;
    let count = 0;
    for (const _ of segmenter.segment(text)) {
        if (++count > 1) return true;
    }
    return false;
}

// Classifies a password `input` event as whole-value replacement ('secure_replace') for browser or
// password-manager fills, or incremental typing ('secure') for single-grapheme keystrokes.
export function secureKind(event, input, segmenter = graphemeSegmenter) {
    if (isAutofilled(input)) return 'secure_replace';
    const type = event?.inputType;
    if (!type || type === 'insertReplacementText') return 'secure_replace';
    if (type === 'insertText') {
        const added = event.data ?? input?.value ?? '';
        if (moreThanOneGrapheme(added, segmenter)) return 'secure_replace';
    }
    return 'secure';
}

// Handles one `input` event on the hidden password input: always empties the DOM value, ignores
// events while no Rune field has focus, and sends fills even when empty so a clear reaches Rust.
export function passwordInput(event, input, key, send) {
    const kind = secureKind(event, input);
    const text = input.value;
    input.value = '';
    if (!key) return;
    if (kind === 'secure_replace' || text) send({ kind, key, text });
}

const BCP47_LANG = /^[A-Za-z]{2,8}(-[A-Za-z0-9]{1,8})*$/;

function fallbackDocLang() {
    const raw = String(globalThis.navigator?.language ?? '').trim();
    return BCP47_LANG.test(raw) ? raw : 'en';
}

function syncDocumentLang(h, nextLang) {
    if (h.embedded || h.clickThroughEmpty) return;
    const document = handleDoc(h);
    const root = document?.documentElement ?? null;
    if (!root) return;
    if (nextLang) {
        if (!h.docLangSaved) {
            h.docLangBefore = root.getAttribute('lang');
            h.docLangSaved = true;
        }
        if (root.getAttribute('lang') !== nextLang) root.setAttribute('lang', nextLang);
    } else if (h.docLangSaved) {
        const restore = h.docLangFallback ?? h.docLangBefore;
        if (restore !== null && restore !== undefined) {
            if (root.getAttribute('lang') !== restore) root.setAttribute('lang', restore);
        } else if (root.getAttribute('lang') !== null) {
            root.removeAttribute('lang');
        }
    }
}

function focusHashTarget(h, id) {
    if (!id) return;
    const target = h.a11y.querySelector(`#${cssEscape(id)}`);
    if (!target || typeof target.focus !== 'function') return;
    if (!/^(A|BUTTON|INPUT|TEXTAREA|SELECT)$/.test(target.tagName) && target.getAttribute('tabindex') === null) {
        target.tabIndex = -1;
        target.setAttribute('tabindex', '-1');
    }
    target.focus({ preventScroll: false });
}

// What a page's mirror needs: focus rings on its links and buttons, and a selection highlight
// over its transparent text. The page can restyle both.
const PAGE_CSS = `[data-rune-a11y] :focus-visible{outline:2px solid var(--rune-focus,Highlight);outline-offset:2px;border-radius:4px}
[data-rune-a11y] ::selection{background:var(--rune-selection,rgba(80,150,255,.35));color:transparent}
[data-rune-a11y] a,[data-rune-a11y] button{color:transparent;-webkit-tap-highlight-color:transparent}
[data-rune-a11y] [data-rune-scroll-x]::-webkit-scrollbar{display:none}`;

// Automation `<input>`/`<textarea>` mirrors keep the real `placeholder` attribute so Playwright
// locators (`getByPlaceholder`) and AT see it while Rune paints the field on the canvas. Browser
// UA stylesheets give `::placeholder` an explicit color that ignores inherited `color:transparent`;
// vendor pseudo-element rules stay separated so an unrecognized selector never invalidates another.
const AUTO_TEXTBOX_CSS = `[data-rune-a11y] input,[data-rune-a11y] textarea{color:transparent!important;-webkit-text-fill-color:transparent!important;caret-color:transparent!important}
[data-rune-a11y] input::placeholder,[data-rune-a11y] textarea::placeholder{color:transparent!important;-webkit-text-fill-color:transparent!important;opacity:0!important}
[data-rune-a11y] input::-webkit-input-placeholder,[data-rune-a11y] textarea::-webkit-input-placeholder{color:transparent!important;-webkit-text-fill-color:transparent!important;opacity:0!important}
[data-rune-a11y] input::selection,[data-rune-a11y] textarea::selection{background:transparent;color:transparent}
[data-rune-a11y] input[type="search"]::-webkit-search-cancel-button,[data-rune-a11y] input[type="search"]::-webkit-search-decoration,[data-rune-a11y] input[type="search"]::-webkit-search-results-button,[data-rune-a11y] input[type="search"]::-webkit-search-results-decoration{display:none!important;-webkit-appearance:none;appearance:none}
[data-rune-a11y] input::-ms-clear{display:none!important}
[data-rune-a11y] input::-ms-reveal{display:none!important}
[data-rune-a11y] input::-webkit-credentials-auto-fill-button{display:none!important;visibility:hidden;pointer-events:none}`;

const MAX_IMAGE_PIXELS = 64 * 1024 * 1024;
const MAX_TRANSCODE_PIXELS = 4_000_000;

function fitTranscodeSize(w, h, maxPixels = MAX_TRANSCODE_PIXELS) {
    if (w * h <= maxPixels) return [w, h];
    const scale = Math.sqrt(maxPixels / (w * h));
    let tw = Math.max(1, Math.floor(w * scale));
    let th = Math.max(1, Math.floor(h * scale));
    if (tw * th > maxPixels) {
        if (tw >= th) tw = Math.max(1, Math.floor(maxPixels / th));
        else th = Math.max(1, Math.floor(maxPixels / tw));
    }
    return [tw, th];
}
const NO_AUTOCORRECT_MODES = new Set(['email', 'url', 'numeric', 'decimal', 'tel', 'none']);
const NO_AUTOCORRECT_AUTOFILL = new Set(['username', 'email', 'one-time-code', 'url', 'tel']);
const WORDS_AUTOCAP_AUTOFILL = new Set(['name', 'given-name', 'family-name', 'organization']);

function isRasterImageType(type) {
    if (typeof type !== 'string') return false;
    const t = type.toLowerCase();
    return t.startsWith('image/') && t !== 'image/svg+xml';
}

function findClipboardImageFile(items, files) {
    const list = [...(items ?? [])];
    const pngItem = list.find(i => i.kind === 'file' && String(i.type ?? '').toLowerCase() === 'image/png');
    if (pngItem) return pngItem.getAsFile?.() ?? undefined;
    const otherItem = list.find(i => i.kind === 'file' && isRasterImageType(i.type));
    if (otherItem) return otherItem.getAsFile?.() ?? undefined;
    if (!list.length && files?.length) {
        const fl = [...files];
        return fl.find(f => String(f.type ?? '').toLowerCase() === 'image/png') ?? fl.find(f => isRasterImageType(f.type));
    }
    return undefined;
}

function clipboardFiles(data) {
    if (!data) return [];
    const direct = data.files ? [...data.files].filter(Boolean) : [];
    if (direct.length) return direct;
    const out = [];
    for (const item of [...(data.items ?? [])]) {
        if (item?.kind !== 'file') continue;
        const file = item.getAsFile?.();
        if (file) out.push(file);
    }
    return out;
}

// Configures HTML input semantics (`type`, `inputMode`, `autocapitalize`, `autocorrect`,
// `spellcheck`, `enterKeyHint`, `autocomplete`, `name`) on the active hidden field.
// Note: active single-line email/numeric inputs stay `type="text"` (with `inputMode="email|numeric|decimal"`
// and `autocomplete`) because WHATWG HTML disallows `selectionStart`/`setSelectionRange` on
// `type="email"` and `type="number"`, while `search`, `url`, `tel`, and `password` support them.
// HTML `<input type="url">` disables autocapitalization and autocorrection regardless of explicit
// attributes, so non-secure URL inputs that explicitly enable either use `type="text"` with
// `inputMode="url"` to preserve the URL keyboard.
function setAttrIfChanged(el, name, value) {
    if (el.getAttribute(name) !== value) el.setAttribute(name, value);
}

function removeAttrIfPresent(el, name) {
    if (el.getAttribute(name) !== null) el.removeAttribute(name);
}

function applyEnterKeyHint(field, mode, secure, hint) {
    const effectiveHint = hint || (!secure && mode === 'search' ? 'search' : '');
    if (effectiveHint) setAttrIfChanged(field, 'enterkeyhint', effectiveHint);
    else removeAttrIfPresent(field, 'enterkeyhint');
}

function applyInputSemantics(field, inputMode, autofill, secure, enterKeyHint = '', autocapitalize = '', autocorrect = '') {
    const mode = inputMode || 'text';
    const af = autofill || '';
    const hint = enterKeyHint || '';
    if (secure) {
        if (field.inputMode !== mode) field.inputMode = mode;
        const nextAf = af || 'current-password';
        if (field.autocomplete !== nextAf) field.autocomplete = nextAf;
        setAttrIfChanged(field, 'autocomplete', nextAf);
        const nextName = af === 'new-password' ? 'new-password' : 'password';
        if (field.name !== nextName) field.name = nextName;
        setAttrIfChanged(field, 'autocorrect', 'off');
        setAttrIfChanged(field, 'autocapitalize', 'off');
        if (field.spellcheck !== false) field.spellcheck = false;
        applyEnterKeyHint(field, mode, true, hint);
        return;
    }
    let nextMode = mode;
    if (field.tagName === 'INPUT') {
        const enableUrlAssist = (!!autocapitalize && autocapitalize !== 'none' && autocapitalize !== 'off')
            || autocorrect === 'on';
        const isUrl = mode !== 'search' && (mode === 'url' || af === 'url');
        const nextType = mode === 'search' ? 'search'
            : isUrl ? (enableUrlAssist ? 'text' : 'url')
            : (mode === 'tel' || af === 'tel') ? 'tel'
            : 'text';
        if (isUrl && enableUrlAssist) nextMode = 'url';
        if (field.type !== nextType) field.type = nextType;
        const name = af && af !== 'off' ? af : (mode !== 'text' && mode !== 'none' ? mode : '');
        if (field.name !== name) field.name = name;
        if (name) setAttrIfChanged(field, 'name', name);
        else removeAttrIfPresent(field, 'name');
    }
    if (field.inputMode !== nextMode) field.inputMode = nextMode;
    const heuristicNoCorrect = NO_AUTOCORRECT_MODES.has(mode) || NO_AUTOCORRECT_AUTOFILL.has(af);
    const heuristicAutoCap = heuristicNoCorrect || mode === 'search'
        ? 'none'
        : WORDS_AUTOCAP_AUTOFILL.has(af)
        ? 'words'
        : 'sentences';
    const autoCap = autocapitalize || heuristicAutoCap;
    const noCorrect = autocorrect === 'off' ? true : autocorrect === 'on' ? false : heuristicNoCorrect;
    setAttrIfChanged(field, 'autocapitalize', autoCap);
    setAttrIfChanged(field, 'autocorrect', noCorrect ? 'off' : 'on');
    if (field.spellcheck !== !noCorrect) field.spellcheck = !noCorrect;
    applyEnterKeyHint(field, mode, false, hint);
    if (af) {
        if (field.autocomplete !== af) field.autocomplete = af;
        setAttrIfChanged(field, 'autocomplete', af);
    } else {
        if (field.autocomplete !== '') field.autocomplete = '';
        removeAttrIfPresent(field, 'autocomplete');
    }
}

const RESERVED_TEST_ID_ATTRS = new Set([
    'id', 'class', 'style', 'role', 'href', 'src', 'srcset', 'sizes',
    'alt', 'title', 'type', 'name', 'value', 'tabindex', 'inert',
    'hidden', 'disabled', 'readonly', 'required', 'placeholder',
    'autocomplete', 'autocorrect', 'autocapitalize', 'inputmode', 'enterkeyhint',
    'spellcheck', 'dir', 'lang', 'start', 'target', 'rel',
    'width', 'height', 'loading', 'decoding', 'wrap', 'novalidate',
    'slot', 'is', 'contenteditable', 'draggable', 'popover',
]);

function safeTestIdAttr(name) {
    if (typeof name !== 'string' || !/^[A-Za-z][A-Za-z0-9_-]*$/.test(name)) return 'data-testid';
    const lower = name.toLowerCase();
    if ((lower.startsWith('on') && !lower.includes('-')) || lower.startsWith('aria-') || lower.startsWith('data-rune-') || RESERVED_TEST_ID_ATTRS.has(lower)) {
        return 'data-testid';
    }
    return lower;
}

function resolveAutomation(opt = false) {
    const v = globalThis.RUNE_AUTOMATION;
    if (v !== undefined) {
        if (typeof v === 'string') {
            const s = v.trim().toLowerCase();
            return s !== '' && s !== '0' && s !== 'false' && s !== 'off';
        }
        return Boolean(v);
    }
    return Boolean(opt);
}

let nextBridgeId = 1;
const handledPastes = new WeakSet();

function ownerDoc(node) {
    return node?.ownerDocument ?? globalThis.document;
}

function ownerWin(nodeOrDoc) {
    const doc = nodeOrDoc && typeof nodeOrDoc.createElement === 'function'
        ? nodeOrDoc
        : nodeOrDoc?.ownerDocument;
    return doc?.defaultView ?? globalThis.window;
}

function handleDoc(h) {
    return h?.doc ?? ownerDoc(h?.canvas);
}

function handleWin(h) {
    return h?.win ?? ownerWin(h?.doc ?? h?.canvas);
}

function rafHostOf(win) {
    return typeof win?.requestAnimationFrame === 'function' ? win : globalThis;
}

function cafHostOf(win) {
    return typeof win?.cancelAnimationFrame === 'function' ? win : globalThis;
}

function computedStyleOf(node) {
    const win = ownerWin(node);
    const host = typeof win?.getComputedStyle === 'function' ? win : globalThis;
    return typeof host.getComputedStyle === 'function' ? host.getComputedStyle(node) : null;
}

function selectionOf(h) {
    const win = handleWin(h);
    const host = typeof win?.getSelection === 'function' ? win : globalThis;
    return typeof host.getSelection === 'function' ? host.getSelection() : null;
}

function hasSelectionApi(h) {
    const win = handleWin(h);
    return typeof win?.getSelection === 'function' || typeof globalThis.getSelection === 'function';
}

function shadowParentOf(node) {
    if (!node || node.parentElement) return null;
    const doc = ownerDoc(node);
    const root = typeof node.getRootNode === 'function' ? node.getRootNode() : null;
    if (!root || root === node || (doc && root === doc)) return null;
    const Shadow = doc?.defaultView?.ShadowRoot ?? globalThis.ShadowRoot;
    const isShadow = (typeof Shadow === 'function' && root instanceof Shadow)
        || (root.nodeType === 11 && 'host' in root);
    return isShadow && typeof root.insertBefore === 'function' ? root : null;
}

function canvasShadowRoot(canvas) {
    if (typeof canvas?.getRootNode !== 'function') return null;
    const doc = ownerDoc(canvas);
    const root = canvas.getRootNode();
    if (!root || root === canvas || (doc && root === doc)) return null;
    return root.host || root.nodeType === 11 ? root : null;
}

function canvasParentContainer(canvas) {
    if (!canvas) return null;
    if (canvas.parentElement) return canvas.parentElement;
    const parent = canvas.parentNode;
    if (parent && parent !== canvas) return parent;
    const shadow = canvasShadowRoot(canvas);
    return shadow && typeof shadow.append === 'function' ? shadow : null;
}

function canvasRootContainer(canvas) {
    const shadow = canvasShadowRoot(canvas);
    return shadow && typeof shadow.append === 'function' ? shadow : ownerDoc(canvas).body;
}

function canvasStyleRoot(canvas) {
    const shadow = canvasShadowRoot(canvas);
    return shadow && typeof shadow.append === 'function' ? shadow : ownerDoc(canvas).head;
}

function ensureA11yFormStyle(h) {
    if (h.page || h.a11yStyle) return;
    const target = shadowParentOf(h.canvas) || canvasStyleRoot(h.canvas);
    if (!target) return;
    const hasAppend = typeof target.append === 'function';
    if (!hasAppend && typeof target.insertBefore !== 'function') return;
    const style = handleDoc(h).createElement('style');
    style.setAttribute('data-rune-a11y-style', '');
    style.textContent = AUTO_TEXTBOX_CSS;
    if (hasAppend) target.append(style);
    else target.insertBefore(style, null);
    h.a11yStyle = style;
}

function syncEmbeddedMirrorBox(h) {
    const canvasShadow = shadowParentOf(h.canvas);
    if (!h.embedded || h.page || (!canvasParentContainer(h.canvas) && !canvasShadow)) return;
    const w = h.canvas.offsetWidth;
    const ht = h.canvas.offsetHeight;
    if (typeof w !== 'number' || typeof ht !== 'number' || w <= 0 || ht <= 0) return;
    const left = typeof h.canvas.offsetLeft === 'number' ? h.canvas.offsetLeft : 0;
    const top = typeof h.canvas.offsetTop === 'number' ? h.canvas.offsetTop : 0;
    for (const layer of [h.a11y, h.focusContainer, h.webImages, h.nativeViews, h.nativeViewsUnder, h.nativeViewsShield]) {
        if (!layer) continue;
        if (canvasShadow && layer.parentElement) continue;
        layer.style.left = `${left}px`;
        layer.style.top = `${top}px`;
        layer.style.right = 'auto';
        layer.style.bottom = 'auto';
        layer.style.width = `${w}px`;
        layer.style.height = `${ht}px`;
    }
}

// Direct typed numeric bridge tags matching `platform/web/input/dom.rs` so high-frequency
// non-text DOM events bypass `JSON.stringify` -> `Zeroizing<String>` -> `rune_json::parse_owned`.
const FAST_MODS = 1;
const FAST_POINTER_CANCEL = 2;
const FAST_A11Y_SETTLE = 3;
const FAST_A11Y_IDLE = 4;
const FAST_A11Y_FLUSH = 5;
const FAST_POINTER_MOTION = 6;
const FAST_HOVER = 7;
const FAST_SCROLL = 8;
const FAST_TOUCH_HANDLE_DRAG = 9;
const FAST_TOUCH_HOLD_CONFIRM = 10;
const DEFAULT_TEXT_INPUT_LABEL = 'Text input';
const DEFAULT_PASSWORD_INPUT_LABEL = 'Password input';

export function mount(canvas, callback, embedded, fitHeight, page, testIdAttr = 'data-testid', automation = false, clickThroughEmpty = false, preserveHostFocus = false, fastCallback = null) {
    const document = ownerDoc(canvas);
    const window = ownerWin(document);
    const instanceId = nextBridgeId++;
    const ctEnabled = !!clickThroughEmpty && !page;
    const phfEnabled = !!preserveHostFocus && !page;
    const clickThroughBefore = ctEnabled ? (canvas.style?.pointerEvents ?? '') : null;
    if (ctEnabled && canvas.style) canvas.style.pointerEvents = 'none';
    const auto = resolveAutomation(automation);
    const form = document.createElement('form');
    form.setAttribute('novalidate', '');
    form.setAttribute('autocomplete', 'on');
    form.style.cssText = 'position:fixed;left:0;top:0;width:0;height:0;margin:0;padding:0;border:0;overflow:visible;pointer-events:none;';
    const textarea = document.createElement('textarea');
    textarea.setAttribute('aria-label', DEFAULT_TEXT_INPUT_LABEL);
    textarea.setAttribute('autocapitalize', 'sentences');
    // It is 1 px wide: wrapped, its every character would be a line to a screen reader reading by
    // line. Unwrapped, a line is what a line break ends.
    textarea.wrap = 'off';
    const input = document.createElement('input');
    input.type = 'text';
    input.setAttribute('aria-label', DEFAULT_TEXT_INPUT_LABEL);
    input.setAttribute('autocapitalize', 'sentences');
    const password = document.createElement('input');
    password.type = 'password';
    password.setAttribute('aria-label', DEFAULT_PASSWORD_INPUT_LABEL);
    password.autocomplete = 'current-password';
    password.setAttribute('autocomplete', 'current-password');
    password.setAttribute('autocorrect', 'off');
    password.setAttribute('autocapitalize', 'off');
    password.spellcheck = false;
    for (const field of [textarea, input, password]) {
        field.style.cssText = 'position:fixed;left:0;top:0;width:1px;height:1px;padding:0;border:0;opacity:0;font-size:16px;resize:none;pointer-events:none;';
        field.tabIndex = -1;
        field.inputMode = coarse() ? 'none' : 'text';
        field.inert = true;
    }
    form.append(input, password);
    canvasRootContainer(canvas).append(textarea, form);
    // The mirror's text is transparent over the canvas. `forced-color-adjust:none` keeps it so in
    // Windows' contrast themes, which would otherwise paint it, on backplates, over what Rune drew.
    const a11y = document.createElement('div');
    a11y.setAttribute('data-rune-a11y', '');
    if (canvas.id) a11y.setAttribute('data-rune-canvas-id', canvas.id);
    a11y.setAttribute('role', 'document');
    // Prevent browser page translators from rewriting only the transparent DOM mirror (for example
    // wrapping text in `<font>` elements) while canvas pixels stay in the original language, which
    // breaks screen-reader parity and hit-mapped selection/copy offsets.
    a11y.setAttribute('translate', 'no');
    a11y.setAttribute('class', 'notranslate');
    let band = null;
    if (page) {
        // The canvas is a band of the page, not a window fixed to the screen: clipped to the
        // page's own height, in the document's flow, so the browser's compositor scrolls the
        // pixels Rune drew rather than moving a fixed layer at a frame's delay.
        band = document.createElement('div');
        band.setAttribute('data-rune-band', '');
        band.style.cssText = 'position:absolute;left:0;top:0;width:100%;height:0;overflow:hidden;overflow:clip;pointer-events:none;';
        canvas.replaceWith(band);
        band.append(canvas);
        a11y.style.cssText = 'position:absolute;left:0;top:0;width:100%;height:0;overflow-x:clip;pointer-events:none;z-index:1;color:transparent;forced-color-adjust:none;touch-action:pan-y pinch-zoom;text-align:start;font-kerning:normal;font-synthesis:none;box-sizing:border-box;';
        const style = document.createElement('style');
        style.textContent = auto ? `${PAGE_CSS}\n${AUTO_TEXTBOX_CSS}` : PAGE_CSS;
        a11y.append(style);
        canvasRootContainer(canvas).append(a11y);
    } else if (embedded && canvasParentContainer(canvas)) {
        const container = canvasParentContainer(canvas);
        const styleHost = canvas.parentElement ?? (canvasShadowRoot(canvas)?.host || null);
        if (styleHost && computedStyleOf(styleHost)?.position === 'static') styleHost.style.position = 'relative';
        a11y.style.cssText = 'position:absolute;inset:0;overflow:hidden;overflow:clip;pointer-events:none;z-index:1;color:transparent;forced-color-adjust:none;text-align:start;font-kerning:normal;font-synthesis:none;box-sizing:border-box;';
        if (canvas.parentElement && typeof canvas.after === 'function') canvas.after(a11y);
        else if (typeof container.insertBefore === 'function') container.insertBefore(a11y, canvas.nextSibling ?? null);
        else if (typeof container.append === 'function') container.append(a11y);
    } else {
        a11y.style.cssText = 'position:fixed;inset:0;overflow:hidden;overflow:clip;pointer-events:none;z-index:1;color:transparent;forced-color-adjust:none;text-align:start;font-kerning:normal;font-synthesis:none;box-sizing:border-box;';
        canvasRootContainer(canvas).append(a11y);
    }
    const h = { instanceId, doc: document, win: window, canvas, form, textarea, input, password, textInputLabel: DEFAULT_TEXT_INPUT_LABEL, passwordInputLabel: DEFAULT_PASSWORD_INPUT_LABEL, textareaUsesFallback: true, inputUsesFallback: true, passwordUsesFallback: true, a11y, focusContainer: null, focusRow: null, focusProxies: null, focusTurn: 0, focusActive: false, focusSemSig: '', focusOwner: null, focusFieldKey: '', focusMirrorEl: null, focusLastJson: null, focusLastPath: '', a11yAutoId: 0, canvasObserver: null, addedRole: false, addedAriaLabel: false, docLangSaved: false, docLangBefore: null, docLangFallback: null, pickStyle: null, a11yStyle: null, automation: auto, testIdAttr: safeTestIdAttr(testIdAttr), a11yNodes: new Map(), a11yMasked: new Set(), a11yByPath: new Map(), a11yPointers: new Map(), a11yCalibrated: new Set(), a11yRecalPending: false, a11yFontGen: 0, sansCss: 'sans-serif', monoCss: 'monospace', measureCache: null, measureCtx: undefined, forwardedClick: null, webImages: null, webImageNodes: new Map(), nativeViews: null, nativeViewsUnder: null, nativeViewsShield: null, nvShieldActive: false, nvShieldClipPath: '', nvCanvasPeBefore: null, nvIsoHost: null, nvIsoBefore: '', nativeViewStyle: null, nativeViewSlots: new Map(), nativeViewFocusedId: null, nvEntering: null, nvReclaiming: false, nvFocusGen: 0, nvListeners: [], nvClosed: false, nvSlotHost: canvas.parentElement ?? null, pageHeight: 0, mirrorSel: false, field: textarea, key: '', base: 0, value: '', domValue: '', crlfs: null,
        inputMode: 'text', enterKeyHint: '', autofill: '', autocapitalize: '', autocorrect: '', peerKey: '', peerSecure: false,
        appIme: false, appImeEnabled: false, appImePending: false, appImePreedit: null, appImeJustEnded: false,
        selection: null, clamped: false, copyText: '', fieldCopyText: null, composing: false, imeSoftReset: false, imeNeedsDomReset: false, imeHardResetGen: 0, imeHardResetPending: false, imeHardResetTimer: 0, composition: '', compositionPending: false, compositionGen: 0, compositionJustEnded: false, compRange: null, preeditDomValue: null, preeditSel: null, shift: false, modBits: 0, listeners: [], syncing: false, focusingField: false, syncGen: 0, disposed: false,
        embedded, fitHeight, page, focused: false, presented: false, swapped: false, staticReady: false, a11yFlushed: false, holdStaticForA11y: false, touchDown: false,
        keepAwakeWanted: false, wakeLockSentinel: null, wakeLockPending: false, wakeLockGen: 0,
        inhibitShortcutsWanted: false, shortcutsLocked: false, shortcutsLockPending: false, shortcutsLockGen: 0, shortcutsInhibitStatus: 'inactive',
        fullScreen: false,
        touchRing: new Float64Array(MAX_TOUCH_TIMESTAMPS * TOUCH_SAMPLE_STRIDE), touchHead: 0, touchLen: 0, pointerMoveTelemetry: [], lastPointerTelemetry: null, wheelMetaQueue: [], touchHoldConfirm: null, activeTouchId: null, activeTouchIds: new Set(), activePointerIds: new Set(), a11yTouchId: null,
        hoverLink: null, hoverLinkLeave: null, hoverLinkBefore: null, hoverClientX: NaN, hoverClientY: NaN,
        forwarding: false, forwardedWheelSource: null, pendingLinkDrag: null, suppressLinkClickUntil: 0,
        lastScrollAt: 0, staticTimer: 0, scrollEls: new Map(), band, mediaKeys: false, keyUsed: false, wheelUsed: null,
        visualViewport: null, appHandlesKeyboard: false, viewportDisplaced: false, keyboardShiftY: 0, resettingScroll: false, realignRaf: 0, realignTimer: 0, realignExhausted: false, pendingFieldBlur: false, domFocused: false, focusGen: 0, reconcileRaf: 0, reconcileTimer: 0, reconcileFollowUp: false,
        pressedPointers: new Map(), pointerEndTimers: new Map(), pointerGen: 0, gesture: { kind: 'idle' }, gestureQueue: [], syntheticGestureWheel: false,
        autoscroll: false, middleDownInAutoscroll: false, suppressMiddlePaste: false, middlePasteTimer: 0, autoscrollSwallowPointerId: null,
        fileDragActive: false, dropEffect: '', dropClaimed: false,
        pointerLocked: false, pointerLockPending: false, pointerLockSeq: 0, pointerLockHasPromise: false, pointerLockCalling: false, pointerLockSyncError: false, pointerLockUnadjustedFailed: false,
        clickThroughEmpty: ctEnabled, clickThroughBefore, ctCapture: false, ctRects: null, ctIntercepting: !ctEnabled, ctClientX: NaN, ctClientY: NaN, ctCapturedPointers: new Set(), ctCapturedTouches: new Set(), ctSuppressHostClickUntil: 0,
        preserveHostFocus: phfEnabled, runeFocused: false, priorHostFocus: null,
        pendingHostTabDir: null, pendingHostTabGen: 0, pendingHostTabTimer: 0,
        tabExiting: false, suppressTabEnter: false, tabExitRestoreTimer: 0, tabExitSavedInert: null };
    registerNativeViewBridge(h);
    h.live = {
        polite: createLiveRegion('polite', h.a11y),
        assertive: createLiveRegion('assertive', h.a11y),
    };
    const onFontsDone = () => onA11yFontsChanged(h);
    let fontHooks = globalThis[FONT_LOAD_HOOKS];
    if (!fontHooks) { fontHooks = new Set(); globalThis[FONT_LOAD_HOOKS] = fontHooks; }
    fontHooks.add(onFontsDone);
    h.listeners.push(() => {
        fontHooks.delete(onFontsDone);
        if (fontHooks.size === 0 && globalThis[FONT_LOAD_HOOKS] === fontHooks) delete globalThis[FONT_LOAD_HOOKS];
    });
    const docFonts = document?.fonts;
    if (docFonts) {
        if (typeof docFonts.addEventListener === 'function') {
            docFonts.addEventListener('loadingdone', onFontsDone);
            h.listeners.push(() => docFonts.removeEventListener?.('loadingdone', onFontsDone));
        }
        if (docFonts.status === 'loading' && docFonts.ready && typeof docFonts.ready.then === 'function') {
            docFonts.ready.then(() => { if (!h.disposed) onFontsDone(); }).catch(() => {});
        }
    }
    if (!embedded && !ctEnabled && typeof document !== 'undefined' && document?.documentElement) {
        const existingLang = document.documentElement.getAttribute('lang');
        if (!existingLang || !existingLang.trim()) {
            const fallback = fallbackDocLang();
            h.docLangBefore = existingLang;
            h.docLangSaved = true;
            h.docLangFallback = fallback;
            document.documentElement.setAttribute('lang', fallback);
        }
    }
    // `after` runs once the event has reached Rust (or was dropped), even when it is deferred.
    const send = (event, after) => {
        const message = JSON.stringify(event);
        const go = () => { try { if (!h.disposed) callback(message); } finally { after?.(); } };
        if (h.syncing) queueMicrotask(go);
        else go();
    };
    h.send = send;
    const sendFast = typeof fastCallback === 'function'
        ? (tag, arg0, x, y) => {
            const u0 = arg0 >>> 0;
            const nx = Number.isFinite(x) ? x : 0;
            const ny = Number.isFinite(y) ? y : 0;
            const go = () => { if (!h.disposed) fastCallback(tag, u0, nx, ny); };
            if (h.syncing) queueMicrotask(go);
            else go();
        }
        : null;
    h.sendFast = sendFast;
    const listen = (target, name, handler, options) => {
        target.addEventListener(name, handler, options);
        h.listeners.push(() => target.removeEventListener(name, handler, options));
    };
    listen(form, 'submit', event => event.preventDefault());
    const ownsTarget = target => ownsBridgeTarget(h, target);
    const modState = (event, name) => typeof event.getModifierState === 'function' && !!event.getModifierState(name);
    const emitModsBits = bits => {
        if (bits === h.modBits) return;
        h.modBits = bits;
        if (sendFast) {
            sendFast(FAST_MODS, bits, 0, 0);
        } else {
            send({
                kind: 'mods',
                shift: !!(bits & 1), ctrl: !!(bits & 2), alt: !!(bits & 4), meta: !!(bits & 8),
                capsLock: !!(bits & 16), numLock: !!(bits & 32), scrollLock: !!(bits & 64), altGraph: !!(bits & 128),
                hyper: !!(bits & 256),
            });
        }
    };
    const clearMods = () => { if (!h.disposed) emitModsBits(0); };
    h.clearMods = clearMods;
    const syncMods = event => {
        const basic = (event.shiftKey ? 1 : 0)
            | (event.ctrlKey ? 2 : 0)
            | (event.altKey ? 4 : 0)
            | (event.metaKey ? 8 : 0);
        const lockBits = event.pointerType === 'touch'
            ? (h.modBits & ~15)
            : (modState(event, 'CapsLock') ? 16 : 0)
                | (modState(event, 'NumLock') ? 32 : 0)
                | (modState(event, 'ScrollLock') ? 64 : 0)
                | (modState(event, 'AltGraph') ? 128 : 0)
                | (modState(event, 'Hyper') ? 256 : 0);
        emitModsBits(basic | lockBits);
    };
    // Refresh modifiers from DOM events before winit's canvas listeners run: winit suppresses
    // ModifiersChanged on pointer/wheel when the canvas lacks focus (e.g. while a text field is
    // focused or in document mode) and emits KeyboardInput before ModifiersChanged.
    for (const name of ['pointerdown', 'pointermove', 'pointerup', 'pointerover', 'pointerout', 'wheel', 'keydown']) {
        listen(window, name, event => { if (ownsFocusTarget(h, rawTarget(event))) syncMods(event); }, { capture: true, passive: true });
    }
    const clearPendingHostTab = () => {
        h.pendingHostTabDir = null;
        h.pendingHostTabGen += 1;
        if (h.pendingHostTabTimer) {
            clearTimeout(h.pendingHostTabTimer);
            h.pendingHostTabTimer = 0;
        }
    };
    if (h.preserveHostFocus) {
        listen(window, 'keydown', event => {
            if (h.disposed) return;
            h.shift = !!event.shiftKey;
            if (event.key !== 'Tab' || event.ctrlKey || event.metaKey || event.altKey || event.isComposing || event.keyCode === 229) return;
            const target = rawTarget(event);
            if (ownsTarget(target) || isMenuTarget(h, target)) return;
            if (h.pendingHostTabTimer) {
                clearTimeout(h.pendingHostTabTimer);
                h.pendingHostTabTimer = 0;
            }
            h.pendingHostTabDir = event.shiftKey ? 'backward' : 'forward';
            const gen = ++h.pendingHostTabGen;
            h.pendingHostTabTimer = setTimeout(() => {
                h.pendingHostTabTimer = 0;
                if (h.pendingHostTabGen === gen) h.pendingHostTabDir = null;
            }, 0);
        }, { capture: true, passive: true });
        listen(window, 'keyup', event => {
            if (!h.disposed) h.shift = !!event.shiftKey;
        }, { capture: true, passive: true });
        listen(window, 'pointerdown', clearPendingHostTab, { capture: true, passive: true });
    }
    // Capture hardware PointerEvent.timeStamp before winit's canvas listeners drop it, so Rune
    // gets real event times for pan velocity, fling hold, and long-press delay compensation
    // without patching vendored winit.
    const writePointerTelemetry = (buf, off, item, fallback) => {
        const pt = item.pointerType || fallback.pointerType || 'mouse';
        const kind = pt === 'touch' ? 1 : pt === 'pen' ? 2 : 0;
        const hasItemId = typeof item.pointerId === 'number' && Number.isFinite(item.pointerId);
        const hasFallbackId = typeof fallback.pointerId === 'number' && Number.isFinite(fallback.pointerId);
        const rawId = hasItemId && !(item !== fallback && item.pointerId === 0 && hasFallbackId) ? item.pointerId : fallback.pointerId;
        const normId = normalizePointerId(rawId);
        const id = Number.isFinite(normId) ? normId : 0;
        if (kind === 0) {
            buf[off] = 0;
            buf[off + 1] = id;
            buf[off + 2] = Number.NaN;
            buf[off + 3] = 0;
            buf[off + 4] = 0;
            buf[off + 5] = 0;
            buf[off + 6] = Number.NaN;
            buf[off + 7] = Number.NaN;
            buf[off + 8] = Number.NaN;
            buf[off + 9] = 0;
            return;
        }
        const rawP = typeof item.pressure === 'number' ? item.pressure : fallback.pressure;
        const rawTx = typeof item.tiltX === 'number' ? item.tiltX : fallback.tiltX;
        const rawTy = typeof item.tiltY === 'number' ? item.tiltY : fallback.tiltY;
        const rawTw = typeof item.twist === 'number' ? item.twist : fallback.twist;
        const rawW = typeof item.width === 'number' ? item.width : fallback.width;
        const rawH = typeof item.height === 'number' ? item.height : fallback.height;
        const rawTp = typeof item.tangentialPressure === 'number' ? item.tangentialPressure : fallback.tangentialPressure;
        const btn = typeof item.button === 'number' ? item.button : fallback.button;
        const btns = typeof item.buttons === 'number' ? item.buttons : (typeof fallback.buttons === 'number' ? fallback.buttons : 0);
        const eraser = btn === 5 || (btns & 32) !== 0;
        const barrel = kind === 2 && (btn === 2 || (btns & 2) !== 0);
        buf[off] = kind;
        buf[off + 1] = id;
        buf[off + 2] = typeof rawP === 'number' && Number.isFinite(rawP) ? rawP : Number.NaN;
        buf[off + 3] = typeof rawTx === 'number' && Number.isFinite(rawTx) ? rawTx : 0;
        buf[off + 4] = typeof rawTy === 'number' && Number.isFinite(rawTy) ? rawTy : 0;
        buf[off + 5] = typeof rawTw === 'number' && Number.isFinite(rawTw) ? rawTw : 0;
        buf[off + 6] = typeof rawW === 'number' && Number.isFinite(rawW) && rawW > 0 ? rawW : Number.NaN;
        buf[off + 7] = typeof rawH === 'number' && Number.isFinite(rawH) && rawH > 0 ? rawH : Number.NaN;
        buf[off + 8] = kind === 2 && typeof rawTp === 'number' && Number.isFinite(rawTp) && rawTp !== 0 ? rawTp : Number.NaN;
        buf[off + 9] = (eraser ? 1 : 0) | (barrel ? 2 : 0);
    };
    const packPointerTelemetry = (item, fallback) => {
        const out = new Array(10);
        writePointerTelemetry(out, 0, item, fallback);
        return out;
    };
    const pushTouchSample = (item, fallback, phase) => {
        let slot;
        if (h.touchLen < MAX_TOUCH_TIMESTAMPS) {
            slot = (h.touchHead + h.touchLen) & TOUCH_RING_MASK;
            h.touchLen++;
        } else {
            slot = h.touchHead;
            h.touchHead = (h.touchHead + 1) & TOUCH_RING_MASK;
        }
        const base = slot * TOUCH_SAMPLE_STRIDE;
        const ring = h.touchRing;
        writePointerTelemetry(ring, base, item, fallback);
        ring[base + 10] = normalizePointerId(fallback.pointerId);
        const rawTs = item !== fallback && !(item.timeStamp > 0) ? fallback.timeStamp : item.timeStamp;
        ring[base + 11] = typeof rawTs === 'number' ? rawTs : Number.NaN;
        ring[base + 12] = phase;
    };
    const recordTouchTimestamp = (phase, event) => {
        if (event.target !== canvas) return;
        const isMove = phase === TOUCH_PHASE_MOVE;
        if (event.pointerType !== 'touch') {
            if (isMove) {
                const coalesced = typeof event.getCoalescedEvents === 'function' ? event.getCoalescedEvents() : null;
                const items = coalesced && coalesced.length > 0 ? coalesced : [event];
                for (const item of items) {
                    const packed = packPointerTelemetry(item, event);
                    h.pointerMoveTelemetry.push(packed);
                    if (h.pointerMoveTelemetry.length > MAX_TOUCH_TIMESTAMPS) h.pointerMoveTelemetry.shift();
                    h.lastPointerTelemetry = packed;
                }
            } else {
                h.pointerMoveTelemetry.length = 0;
                h.lastPointerTelemetry = packPointerTelemetry(event, event);
            }
            return;
        }
        // winit routes chorded pointermove (button !== -1) as a button press, not a touch move.
        if (isMove && typeof event.button === 'number' && event.button !== -1) return;
        const coalesced = isMove && typeof event.getCoalescedEvents === 'function' ? event.getCoalescedEvents() : null;
        if (coalesced && coalesced.length > 0) {
            for (let i = 0; i < coalesced.length; i++) {
                pushTouchSample(coalesced[i], event, phase);
            }
        } else {
            pushTouchSample(event, event, phase);
        }
    };
    const pushWebGesture = (phase, scaleDelta, rotDelta, x, y, cancelled, sourceEvent) => {
        if (h.disposed) return;
        if (h.gestureQueue.length >= MAX_WHEEL_META) h.gestureQueue.shift();
        h.gestureQueue.push([phase, scaleDelta, rotDelta, x, y, cancelled ? 1 : 0]);
        const modBits = h.modBits;
        const init = {
            deltaX: 0,
            deltaY: 0,
            deltaZ: 0,
            deltaMode: 0,
            shiftKey: sourceEvent ? !!sourceEvent.shiftKey : (modBits & 1) !== 0,
            ctrlKey: sourceEvent ? !!sourceEvent.ctrlKey : (modBits & 2) !== 0,
            altKey: sourceEvent ? !!sourceEvent.altKey : (modBits & 4) !== 0,
            metaKey: sourceEvent ? !!sourceEvent.metaKey : (modBits & 8) !== 0,
            bubbles: false,
            cancelable: false,
        };
        const wake = typeof WheelEvent === 'function'
            ? new WheelEvent('wheel', init)
            : Object.assign({ type: 'wheel', defaultPrevented: false, preventDefault() { this.defaultPrevented = true; } }, init);
        h.syntheticGestureWheel = true;
        try { canvas.dispatchEvent(wake); }
        finally { h.syntheticGestureWheel = false; }
    };
    const gesturePoint = event => {
        if (event && Number.isFinite(event.clientX) && Number.isFinite(event.clientY)) {
            const r = canvas.getBoundingClientRect();
            return [event.clientX - r.left, event.clientY - r.top];
        }
        return [Number.NaN, Number.NaN];
    };
    const clearGestureTimer = state => {
        if (state?.kind === 'forwarding' && state.cancelTimer) {
            clearTimeout(state.cancelTimer);
            state.cancelTimer = 0;
        }
    };
    const armGestureWatchdog = state => {
        clearGestureTimer(state);
        state.cancelTimer = setTimeout(() => {
            if (h.gesture === state) {
                state.cancelTimer = 0;
                stepGesture({ kind: 'cancel' });
            }
        }, GESTURE_INACTIVITY_MS);
    };
    // Explicit Safari/WebKit GestureEvent state machine:
    //   idle | probing { claimed } | touch | forwarding { lastX, lastY, prevScale, prevRotation, cancelTimer }
    const stepGesture = ev => {
        const cur = h.gesture;
        switch (ev.kind) {
            case 'start': {
                if (!ownsTarget(ev.target)) return false;
                if (cur.kind === 'forwarding') {
                    clearGestureTimer(cur);
                    h.gesture = { kind: 'idle' };
                    pushWebGesture(GESTURE_PHASE_ENDED, 0, 0, cur.lastX, cur.lastY, true, null);
                }
                const [gx, gy] = gesturePoint(ev.domEvent);
                const payload = { kind: 'gesture_start' };
                if (Number.isFinite(gx) && Number.isFinite(gy)) {
                    payload.x = gx;
                    payload.y = gy;
                }
                const probe = { kind: 'probing', claimed: false };
                h.gesture = probe;
                send(payload);
                const claimed = h.gesture === probe && probe.claimed;
                if (!claimed) {
                    if (h.gesture === probe) h.gesture = { kind: 'idle' };
                    return false;
                }
                if (h.activeTouchIds.size > 0) {
                    h.gesture = { kind: 'touch' };
                    return true;
                }
                const next = {
                    kind: 'forwarding',
                    lastX: gx,
                    lastY: gy,
                    prevScale: Number.isFinite(ev.domEvent?.scale) && ev.domEvent.scale > 0 ? ev.domEvent.scale : 1,
                    prevRotation: Number.isFinite(ev.domEvent?.rotation) ? ev.domEvent.rotation : 0,
                    cancelTimer: 0,
                };
                h.gesture = next;
                armGestureWatchdog(next);
                pushWebGesture(GESTURE_PHASE_BEGAN, 0, 0, gx, gy, false, ev.domEvent);
                return true;
            }
            case 'change': {
                if ((cur.kind !== 'touch' && cur.kind !== 'forwarding') || !ownsTarget(ev.target)) return false;
                if (cur.kind === 'touch') return true;
                armGestureWatchdog(cur);
                const [gx, gy] = gesturePoint(ev.domEvent);
                if (Number.isFinite(gx) && Number.isFinite(gy)) {
                    cur.lastX = gx;
                    cur.lastY = gy;
                }
                let scaleDelta = 0;
                if (Number.isFinite(ev.domEvent?.scale) && ev.domEvent.scale > 0) {
                    if (cur.prevScale > 0) scaleDelta = (ev.domEvent.scale / cur.prevScale) - 1;
                    cur.prevScale = ev.domEvent.scale;
                }
                let rotDelta = 0;
                if (Number.isFinite(ev.domEvent?.rotation)) {
                    // Safari GestureEvent.rotation is clockwise-positive degrees; Rune RotateEvent is CCW-positive.
                    const rawRot = ev.domEvent.rotation - cur.prevRotation;
                    rotDelta = rawRot !== 0 ? -rawRot : 0;
                    cur.prevRotation = ev.domEvent.rotation;
                }
                if (scaleDelta !== 0 || rotDelta !== 0) {
                    pushWebGesture(GESTURE_PHASE_CHANGED, scaleDelta, rotDelta, cur.lastX, cur.lastY, false, ev.domEvent);
                }
                return true;
            }
            case 'end': {
                clearGestureTimer(cur);
                h.gesture = { kind: 'idle' };
                if (cur.kind === 'forwarding') {
                    const [gx, gy] = gesturePoint(ev.domEvent);
                    const ex = Number.isFinite(gx) && Number.isFinite(gy) ? gx : cur.lastX;
                    const ey = Number.isFinite(gx) && Number.isFinite(gy) ? gy : cur.lastY;
                    let scaleDelta = 0;
                    if (Number.isFinite(ev.domEvent?.scale) && ev.domEvent.scale > 0 && cur.prevScale > 0) {
                        scaleDelta = (ev.domEvent.scale / cur.prevScale) - 1;
                    }
                    let rotDelta = 0;
                    if (Number.isFinite(ev.domEvent?.rotation)) {
                        const rawRot = ev.domEvent.rotation - cur.prevRotation;
                        rotDelta = rawRot !== 0 ? -rawRot : 0;
                    }
                    pushWebGesture(GESTURE_PHASE_ENDED, scaleDelta, rotDelta, ex, ey, false, ev.domEvent);
                }
                return false;
            }
            case 'cancel': {
                clearGestureTimer(cur);
                h.gesture = { kind: 'idle' };
                if (cur.kind === 'forwarding') {
                    pushWebGesture(GESTURE_PHASE_ENDED, 0, 0, cur.lastX, cur.lastY, true, null);
                }
                return false;
            }
            case 'touch_down': {
                if (cur.kind === 'forwarding') {
                    clearGestureTimer(cur);
                    h.gesture = { kind: 'idle' };
                    pushWebGesture(GESTURE_PHASE_ENDED, 0, 0, cur.lastX, cur.lastY, true, null);
                }
                return false;
            }
        }
        return false;
    };
    h.clearGestureTimer = () => clearGestureTimer(h.gesture);
    const clearPointerEndTimer = pid => {
        const id = h.pointerEndTimers.get(pid);
        if (id) {
            clearTimeout(id);
            h.pointerEndTimers.delete(pid);
        }
    };
    const clearAllPointerEndTimers = () => {
        for (const id of h.pointerEndTimers.values()) clearTimeout(id);
        h.pointerEndTimers.clear();
    };
    h.clearAllPointerEndTimers = clearAllPointerEndTimers;
    listen(window, 'pointerdown', event => {
        if (typeof event.pointerId === 'number') {
            h.activePointerIds.add(event.pointerId);
        }
        if (ownsTarget(event.target)) {
            clearImeHardReset(h);
            if (event.pointerType) h.lastPointerType = event.pointerType;
        }
        if (ownsTarget(event.target) && typeof event.pointerId === 'number') {
            clearPointerEndTimer(event.pointerId);
            h.pressedPointers.set(event.pointerId, ++h.pointerGen);
        }
        if (ownsTarget(event.target) && event.button === 1 && h.autoscroll) {
            h.middleDownInAutoscroll = true;
        }
        const touchPid = event.pointerType === 'touch' ? normalizePointerId(event.pointerId) : Number.NaN;
        if (Number.isFinite(touchPid)) {
            h.activeTouchIds.add(touchPid);
            stepGesture({ kind: 'touch_down' });
        }
        if (event.target === canvas && Number.isFinite(touchPid) && h.activeTouchId === null) {
            h.activeTouchId = touchPid;
        }
        recordTouchTimestamp(TOUCH_PHASE_DOWN, event);
    }, { capture: true, passive: true });
    const RECONCILE_BACKOFF_MS = [40, 120, 400, 1200, 1200];
    const cancelReconcile = () => {
        if (h.reconcileRaf) {
            const cafHost = cafHostOf(window);
            if (typeof cafHost.cancelAnimationFrame === 'function') cafHost.cancelAnimationFrame(h.reconcileRaf);
            else clearTimeout(h.reconcileRaf);
            h.reconcileRaf = 0;
        }
        if (h.reconcileTimer) {
            clearTimeout(h.reconcileTimer);
            h.reconcileTimer = 0;
        }
        h.reconcileFollowUp = false;
    };
    const reconcileFocus = (clearPending = false) => {
        if (h.disposed || h.syncing) return false;
        if (h.activeTouchId !== null || h.pressedPointers.size > 0) return false;
        if (clearPending) h.pendingFieldBlur = false;
        if (!h.key || !h.domFocused || typeof h.menu?.done === 'function') return false;
        if (isFieldFocused(h)) return false;
        if (typeof document.hasFocus === 'function' && !document.hasFocus()) return false;
        if (document.hidden) return false;
        h.pendingFieldBlur = false;
        h.domFocused = false;
        h.imeSoftReset = false;
        h.imeNeedsDomReset = false;
        clearImeHardReset(h);
        clearPreeditState(h);
        cancelReconcile();
        send({ kind: 'field_blur', key: h.key });
        return true;
    };
    // Bounded reconciliation after blur, focusout, focusin, window focus, visibility return, or
    // visualViewport resize so event-order races (delayed activeElement settlement, transient
    // window blur during keyboard hide, or visualViewport retraction after a suppressed blur)
    // clear a stale caret without adding any idle timer or frame loop. Tagged with focusGen so a
    // newer focus cancels any stale check. When followUp is true (blur/focusout fired while
    // activeElement was still h.field), a short bounded back-off checks at next rAF, +40, +120,
    // +400, +1200, and +1200 ms (~3 s total) and then stops; document focusin and subsequent user
    // input (keydown/wheel/pointermove/pointerup) catch arbitrarily late settles at zero idle cost.
    const scheduleReconcile = (followUp = false) => {
        if (h.disposed || !h.key || !h.domFocused) return;
        if (followUp) h.reconcileFollowUp = true;
        if (h.reconcileRaf) return;
        if (h.reconcileTimer) {
            if (isFieldFocused(h)) return;
            clearTimeout(h.reconcileTimer);
            h.reconcileTimer = 0;
        }
        const gen = h.focusGen;
        const scheduleBackoff = idx => {
            if (idx >= RECONCILE_BACKOFF_MS.length || h.disposed || gen !== h.focusGen) {
                h.pendingFieldBlur = false;
                h.reconcileFollowUp = false;
                return;
            }
            if (!h.key || !h.domFocused || !isFieldFocused(h)) {
                reconcileFocus(true);
                return;
            }
            h.reconcileTimer = setTimeout(() => {
                h.reconcileTimer = 0;
                if (h.disposed || gen !== h.focusGen) return;
                const last = idx + 1 >= RECONCILE_BACKOFF_MS.length;
                if (reconcileFocus(last)) return;
                if (!last && h.reconcileFollowUp && h.key && h.domFocused && isFieldFocused(h)) {
                    scheduleBackoff(idx + 1);
                } else {
                    h.pendingFieldBlur = false;
                    h.reconcileFollowUp = false;
                }
            }, RECONCILE_BACKOFF_MS[idx]);
        };
        const run = () => {
            h.reconcileRaf = 0;
            if (h.disposed || gen !== h.focusGen) return;
            const more = h.reconcileFollowUp;
            if (reconcileFocus(!more)) return;
            if (more && !h.disposed && gen === h.focusGen && h.key && h.domFocused && isFieldFocused(h)) {
                scheduleBackoff(0);
            } else {
                h.pendingFieldBlur = false;
                h.reconcileFollowUp = false;
            }
        };
        const rafHost = rafHostOf(window);
        if (typeof rafHost.requestAnimationFrame === 'function') {
            h.reconcileRaf = rafHost.requestAnimationFrame(run);
        } else {
            h.reconcileRaf = setTimeout(run, 0);
        }
    };
    h.cancelReconcile = cancelReconcile;
    h.scheduleReconcile = scheduleReconcile;
    const checkFieldBlur = () => {
        if (!h.pendingFieldBlur) return;
        if (!reconcileFocus(false)) scheduleReconcile(true);
        h.realignExhausted = false;
        resetAppScrollDrift(h);
    };
    const reconcileOnActivity = () => {
        if (h.disposed || h.syncing || !h.key || !h.domFocused || typeof h.menu?.done === 'function') return;
        if (isFieldFocused(h)) return;
        reconcileFocus(false);
    };
    listen(document, 'focusin', event => {
        if (h.inhibitShortcutsWanted) reconcileKeyboardLock(h);
        const target = rawTarget(event);
        if (h.preserveHostFocus && target && !ownsTarget(target) && !isMenuTarget(h, target) && !target?.hasAttribute?.('data-rune-clipboard')) {
            h.priorHostFocus = null;
        }
        if (h.disposed || h.syncing || !h.key || !h.domFocused || typeof h.menu?.done === 'function') return;
        if (event.target === h.field || event.target?.hasAttribute?.('data-rune-clipboard')) return;
        h.pendingFieldBlur = true;
        queueMicrotask(checkFieldBlur);
    });
    listen(window, 'keydown', reconcileOnActivity, { capture: true, passive: true });
    listen(window, 'wheel', reconcileOnActivity, { capture: true, passive: true });
    listen(window, 'pointermove', event => {
        recordTouchTimestamp(TOUCH_PHASE_MOVE, event);
        reconcileOnActivity();
    }, { capture: true, passive: true });
    const finishPointer = (pid, gen) => {
        if (gen === undefined || h.pressedPointers.get(pid) !== gen) return;
        clearPointerEndTimer(pid);
        h.pressedPointers.delete(pid);
        if (h.disposed) return;
        if (h.pressedPointers.size === 0) {
            if (!hasActiveTouchOrPointer(h)) h.realignExhausted = false;
            applyKeyboardShift(h);
            if (h.clickThroughEmpty) updateClickThrough(h, false);
        }
        if (h.pendingFieldBlur) queueMicrotask(checkFieldBlur);
        else if (h.key && h.domFocused && !isFieldFocused(h)) queueMicrotask(reconcileOnActivity);
    };
    const capturePointerEnd = event => {
        const pid = event.pointerId;
        if (!h.forwarding && event.button === 1 && (h.autoscroll || h.middleDownInAutoscroll)) {
            h.middleDownInAutoscroll = false;
            armMiddlePasteSuppression(h);
        }
        if (!h.forwarding && h.autoscrollSwallowPointerId !== null && (pid ?? 1) === h.autoscrollSwallowPointerId) {
            h.autoscrollSwallowPointerId = null;
            if (event.target !== canvas) forwardPointerToCanvas(h, event.type, event);
        }
        const hadActivePointer = typeof pid === 'number' && h.activePointerIds.delete(pid);
        const touchPid = event.pointerType === 'touch' ? normalizePointerId(pid) : Number.NaN;
        if (Number.isFinite(touchPid)) {
            h.activeTouchIds.delete(touchPid);
            if (touchPid === h.activeTouchId) h.activeTouchId = null;
        }
        // Fallback if a page listener stops propagation before window bubble phase runs;
        // tagged with this press's generation and cancelled on bubblePointerEnd or a new press.
        const gen = typeof pid === 'number' ? h.pressedPointers.get(pid) : undefined;
        if (gen !== undefined) {
            clearPointerEndTimer(pid);
            h.pointerEndTimers.set(pid, setTimeout(() => {
                h.pointerEndTimers.delete(pid);
                finishPointer(pid, gen);
            }, 0));
        } else {
            if ((hadActivePointer || event.pointerType === 'touch') && !h.disposed && !hasActiveTouchOrPointer(h)) {
                h.realignExhausted = false;
                resetAppScrollDrift(h);
            }
            if (h.pendingFieldBlur) queueMicrotask(checkFieldBlur);
        }
        recordTouchTimestamp(event.type === 'pointercancel' ? TOUCH_PHASE_CANCEL : TOUCH_PHASE_UP, event);
    };
    // Release pressedPointers in window bubble phase — AFTER winit's target-phase listener on
    // canvas has already read offsetX/offsetY and completed the press. (A microtask queued from
    // capture phase runs at the per-listener microtask checkpoint BEFORE canvas's listener.)
    const bubblePointerEnd = event => {
        const pid = event.pointerId;
        if (typeof pid === 'number') finishPointer(pid, h.pressedPointers.get(pid));
    };
    listen(window, 'pointerup', capturePointerEnd, { capture: true, passive: true });
    listen(window, 'pointercancel', capturePointerEnd, { capture: true, passive: true });
    listen(window, 'pointerup', bubblePointerEnd, { passive: true });
    listen(window, 'pointercancel', bubblePointerEnd, { passive: true });
    listen(window, 'keyup', event => {
        const target = rawTarget(event);
        if (ownsFocusTarget(h, target) && !(target === canvas && MOD_KEYS.includes(event.key))) syncMods(event);
    }, { capture: true, passive: true });
    // Let winit deliver a modifier key's own release on the canvas before clearing its flag so
    // on_physical_input handlers see the key-up first.
    listen(window, 'keyup', event => {
        if (rawTarget(event) === canvas && MOD_KEYS.includes(event.key)) syncMods(event);
    }, { passive: true });
    const resetClickThroughSession = () => {
        if (!h.clickThroughEmpty) return;
        h.ctCapturedPointers.clear();
        h.ctCapturedTouches.clear();
        h.ctSuppressHostClickUntil = 0;
        h.ctClientX = NaN;
        h.ctClientY = NaN;
        updateClickThrough(h, false);
    };
    listen(window, 'blur', () => { h.modBits = 0; h.activeTouchId = null; h.activeTouchIds.clear(); h.activePointerIds.clear(); h.a11yTouchId = null; h.a11yPointers.clear(); h.forwardedClick = null; h.pendingLinkDrag = null; h.pendingFieldBlur = false; h.realignExhausted = false; stepGesture({ kind: 'cancel' }); resetAutoscrollState(h); clearAllPointerEndTimers(); h.pressedPointers.clear(); applyKeyboardShift(h); disarmLink(h); disarmMenu(h); resetClickThroughSession(); noteNativeViewIframeFocus(h); releaseKeyboardLock(h, 'inactive'); });
    listen(window, 'focus', () => { if (h.key && h.domFocused && !isFieldFocused(h)) scheduleReconcile(false); reconcileKeyboardLock(h); });
    listen(document, 'visibilitychange', () => {
        if (document.hidden) {
            h.modBits = 0; h.activeTouchId = null; h.activeTouchIds.clear(); h.activePointerIds.clear(); h.a11yTouchId = null; h.a11yPointers.clear(); h.forwardedClick = null; h.pendingLinkDrag = null; h.pendingFieldBlur = false; h.realignExhausted = false; stepGesture({ kind: 'cancel' }); resetAutoscrollState(h); clearAllPointerEndTimers(); h.pressedPointers.clear(); applyKeyboardShift(h); disarmLink(h); disarmMenu(h); resetClickThroughSession();
        } else if (h.key && h.domFocused && !isFieldFocused(h)) {
            scheduleReconcile(false);
        }
    });
    listen(document, 'pointerlockchange', () => {
        if (h.disposed) return;
        const locked = document.pointerLockElement === canvas;
        if (locked) {
            if (h.pointerLocked) {
                // Second pointerlockchange from an in-place option upgrade (W3C Pointer Lock 2.0
                // step 6.3.2): already locked, no duplicate event to Rust.
                return;
            }
            if (!h.pointerLockPending) {
                // Lock arrived after Rune cancelled or unmounted: exit immediately.
                if (typeof document.exitPointerLock === 'function') {
                    try { document.exitPointerLock(); } catch {}
                }
                return;
            }
            h.pointerLocked = true;
            h.pointerLockPending = false;
            h.pointerLockHasPromise = false;
            const seq = h.pointerLockSeq;
            if (h.clickThroughEmpty) updateClickThrough(h, false);
            send({ kind: 'pointer_lock', locked: true });
            upgradeUnadjustedMovement(h, seq);
        } else if (h.pointerLocked) {
            h.pointerLocked = false;
            h.pointerLockPending = false;
            h.pointerLockHasPromise = false;
            if (h.clickThroughEmpty) updateClickThrough(h, false);
            send({ kind: 'pointer_lock', locked: false });
        }
    });
    listen(document, 'pointerlockerror', () => {
        if (h.disposed || h.pointerLockHasPromise || !h.pointerLockPending) return;
        if (h.pointerLockCalling) { h.pointerLockSyncError = true; return; }
        h.pointerLockPending = false;
        send({ kind: 'pointer_lock', locked: false, refused: true });
    });
    const onFullScreenChange = () => {
        if (h.disposed) return;
        const active = isHandleFullScreen(h);
        if (active === h.fullScreen) return;
        h.fullScreen = active;
        send({ kind: 'fullscreen', active });
        reconcileKeyboardLock(h);
    };
    const onOwnedFocusOut = event => {
        if (h.disposed || h.syncing) return;
        const leaving = rawTarget(event);
        if (!ownsFocusTarget(h, leaving)) return;
        if (!ownsFocusTarget(h, blurTarget(h, event, leaving))) clearMods();
    };
    listen(document, 'focusout', event => {
        onOwnedFocusOut(event);
        if (h.inhibitShortcutsWanted) queueMicrotask(() => { if (!h.disposed) reconcileKeyboardLock(h); });
    });
    const focusShadow = canvasShadowRoot(canvas);
    if (focusShadow && typeof focusShadow.addEventListener === 'function' && typeof focusShadow.removeEventListener === 'function') {
        listen(focusShadow, 'focusout', onOwnedFocusOut);
    }
    listen(document, 'fullscreenchange', onFullScreenChange);
    listen(document, 'webkitfullscreenchange', onFullScreenChange);
    if (isHandleFullScreen(h)) {
        queueMicrotask(() => {
            if (!h.disposed) onFullScreenChange();
        });
    }
    listen(document, 'pointermove', event => {
        if (!h.pointerLocked || document.pointerLockElement !== canvas) return;
        if (event.pointerType && event.pointerType !== 'mouse') return;
        const dx = typeof event.movementX === 'number' ? event.movementX : 0;
        const dy = typeof event.movementY === 'number' ? event.movementY : 0;
        if (dx === 0 && dy === 0) return;
        if (sendFast) sendFast(FAST_POINTER_MOTION, 0, dx, dy);
        else send({ kind: 'pointer_motion', dx, dy });
    }, { capture: true, passive: true });
    function changed(field, preedit = false, replaceEqual = false, cancel = false) {
        const val = field.value;
        const rawStart = typeof field.selectionStart === 'number' ? field.selectionStart : val.length;
        const rawEnd = typeof field.selectionEnd === 'number' ? field.selectionEnd : val.length;
        const backward = field.selectionDirection === 'backward';
        const expected = h.value;
        const prevSel = h.selection;
        const clampSel = h.clamped && prevSel && prevSel[0] < prevSel[1]
            && (prevSel[0] === 0 || prevSel[1] === h.domValue.length)
            ? prevSel
            : null;
        const edit = replacement(
            h.domValue, val, preedit ? h.composition : '', rawEnd, clampSel, replaceEqual,
            Math.min(rawStart, rawEnd), Math.max(rawStart, rawEnd), preedit ? h.compRange : null,
        );
        const start = domToRaw(edit.start, h.crlfs);
        const end = domToRaw(edit.end, h.crlfs);
        const mapNext = pos => {
            const insertedEnd = edit.start + edit.text.length;
            if (pos <= edit.start) return domToRaw(pos, h.crlfs);
            if (pos <= insertedEnd) return start + (pos - edit.start);
            return start + edit.text.length + (domToRaw(edit.end + (pos - insertedEnd), h.crlfs) - end);
        };
        const [rStart, rEnd, rBack] = cancel && prevSel
            && prevSel[0] < prevSel[1] && rawStart === rawEnd
            && (rawEnd === prevSel[0] || rawEnd === prevSel[1] || rawEnd === 0 || rawEnd === val.length)
            ? [prevSel[0], prevSel[1], prevSel[2] === 'backward']
            : [rawStart, rawEnd, backward];
        const selStart = mapNext(rStart);
        const selEnd = mapNext(rEnd);
        if (!preedit) {
            clearPreeditState(h);
            // Advance the mirrored snapshot optimistically before `send(...)` so back-to-back
            // QuickType / swipe-to-type / dictation `input` events within a single frame diff
            // against the updated text instead of stale `h.domValue`. A synchronous `sync()`
            // triggered inside `send(...)` (e.g. max-length clamp or formatter) overwrites this
            // with Rust's authoritative state.
            const nextValue = expected.slice(0, start) + edit.text + expected.slice(end);
            const { dom, crlfs } = normalizeTextarea(nextValue);
            h.value = nextValue;
            h.domValue = dom;
            h.crlfs = crlfs;
            const noopClamp = h.clamped && (cancel || (nextValue === expected && start === end && edit.text.length === 0));
            if (!noopClamp) {
                h.selection = [Math.min(rawStart, rawEnd), Math.max(rawStart, rawEnd), backward ? 'backward' : 'forward'];
                if (h.clamped && (start === 0 || end === expected.length)) h.clamped = false;
            }
        } else if (edit.text.length > 0) {
            h.compRange = [edit.start, edit.end];
            h.preeditDomValue = val;
            h.preeditSel = [rawStart, rawEnd, backward];
        } else {
            clearPreeditState(h);
        }
        const msg = { kind: preedit ? 'preedit' : 'edit', key: h.key, base: h.base, expected,
            start, end, text: edit.text,
            anchor: rBack ? selEnd : selStart,
            focus: rBack ? selStart : selEnd };
        if (cancel && !preedit) msg.cancel = true;
        send(msg);
    }
    const isAppImeField = field => !h.key && h.appIme && field === textarea && h.field === textarea;
    const setAppImeEnabled = enabled => {
        const next = !!enabled;
        if (h.appImeEnabled === next) return;
        h.appImeEnabled = next;
        send({ kind: 'ime', phase: next ? 'enabled' : 'disabled' });
    };
    h.setAppImeEnabled = setAppImeEnabled;
    const emitAppImePreedit = (text, start, end) => {
        const t = text ?? '';
        if (t === '') {
            if (h.appImePreedit === null) return;
            h.appImePreedit = null;
            send({ kind: 'ime', phase: 'preedit', text: '' });
            return;
        }
        const sig = `${t}\0${start}\0${end}`;
        if (h.appImePreedit === sig) return;
        h.appImePreedit = sig;
        send({ kind: 'ime', phase: 'preedit', text: t, start, end });
    };
    const readAppImePreedit = (field, text) => {
        const len = text.length;
        const hasRange = field.value === text
            && typeof field.selectionStart === 'number'
            && typeof field.selectionEnd === 'number';
        const rawStart = hasRange ? Math.max(0, Math.min(len, field.selectionStart)) : len;
        const rawEnd = hasRange ? Math.max(0, Math.min(len, field.selectionEnd)) : len;
        return { text, start: Math.min(rawStart, rawEnd), end: Math.max(rawStart, rawEnd) };
    };
    const releaseProxyFocus = field => {
        if (h.disposed || h.key || h.appIme || activeElementIn(h) !== field || typeof h.menu?.done === 'function') return;
        if (h.preserveHostFocus && h.tabExiting) {
            handOffCanvasTabExit(h, field);
            return;
        }
        if (h.preserveHostFocus && !h.runeFocused) {
            releaseHostFocus(h, field);
            return;
        }
        if (!h.page) h.canvas.focus({ preventScroll: true });
        if (activeElementIn(h) === field) field.blur?.();
    };
    const key = (name, event = {}, after) => send({ kind: 'key', key: name, code: event.code ?? '', shift: !!event.shiftKey,
        ctrl: !!event.ctrlKey, alt: !!event.altKey, meta: !!event.metaKey, repeat: !!event.repeat }, after);
    const syncComposingSelection = textField => {
        if (h.disposed || h.syncing || !h.composing
            || (textField !== textarea && textField !== input)
            || h.field !== textField || activeElementIn(h) !== textField) return;
        if (isAppImeField(textField)) {
            if (!h.appImePending && textField.value) {
                const p = readAppImePreedit(textField, textField.value);
                emitAppImePreedit(p.text, p.start, p.end);
            }
            return;
        }
        if (!h.key || h.compositionPending || h.preeditDomValue === null || textField.value !== h.preeditDomValue) return;
        if (typeof textField.selectionStart !== 'number' || typeof textField.selectionEnd !== 'number') return;
        const s = textField.selectionStart;
        const e = textField.selectionEnd;
        const b = textField.selectionDirection === 'backward';
        const prev = h.preeditSel;
        if (prev && prev[0] === s && prev[1] === e && (s === e || prev[2] === b)) return;
        changed(textField, true);
    };
    const syncFieldSelection = textField => {
        if (h.disposed || h.syncing || h.focusingField || !h.key
            || (textField !== textarea && textField !== input)
            || h.field !== textField || activeElementIn(h) !== textField
            || textField.value !== h.domValue) return;
        if (!h.composing && h.imeHardResetPending && h.imeHardResetGen !== 0 && h.imeHardResetGen === h.syncGen) {
            reselect(h);
            return;
        }
        if (h.composing && h.preeditDomValue === null && h.clamped && h.selection && h.selection[0] < h.selection[1]) return;
        if (typeof textField.selectionStart !== 'number' || typeof textField.selectionEnd !== 'number') return;
        const s = Math.min(textField.selectionStart, textField.selectionEnd);
        const e = Math.max(textField.selectionStart, textField.selectionEnd);
        const domStart = boundary(h.domValue, s, false);
        const domEnd = s === e ? domStart : boundary(h.domValue, e, true);
        const backward = domStart < domEnd && textField.selectionDirection === 'backward';
        const dir = backward ? 'backward' : 'forward';
        if (h.selection && h.selection[0] === domStart && h.selection[1] === domEnd && (domStart === domEnd || h.selection[2] === dir)) return;
        const selStart = domToRaw(domStart, h.crlfs);
        const selEnd = domStart === domEnd ? selStart : domToRaw(domEnd, h.crlfs);
        h.selection = [domStart, domEnd, dir];
        if (h.composing && h.preeditDomValue === null) h.compRange = [domStart, domEnd];
        send({ kind: 'selection', key: h.key, base: h.base, expected: h.value,
            anchor: backward ? selEnd : selStart,
            focus: backward ? selStart : selEnd });
    };
    const onSelectionEvent = textField => {
        if (h.composing && (h.preeditDomValue !== null || isAppImeField(textField))) {
            syncComposingSelection(textField);
        } else if (!h.composing || (!h.compositionPending && h.preeditDomValue === null)) {
            syncFieldSelection(textField);
        }
    };
    for (const textField of [textarea, input]) {
        listen(textField, 'input', event => {
            if (textField === input && h.field !== input) {
                const text = input.value;
                input.value = '';
                if (h.peerKey && !h.peerSecure) send({ kind: 'autofill', key: h.peerKey, text, secure: false });
                return;
            }
            if (isAppImeField(textField)) {
                if (h.composing || event.isComposing) {
                    h.appImePending = false;
                    const p = readAppImePreedit(textField, textField.value);
                    emitAppImePreedit(p.text, p.start, p.end);
                    return;
                }
                const val = textField.value;
                textField.value = '';
                if (h.appImeJustEnded && event.inputType === 'insertFromComposition') return;
                const type = event.inputType;
                if (!type || type === 'insertText' || type === 'insertReplacementText' || type === 'insertFromComposition') {
                    const text = typeof event.data === 'string' && event.data.length > 0 ? event.data : val;
                    if (text) send({ kind: 'ime', phase: 'commit', text });
                }
                return;
            }
            // No Rune field has the keyboard: nothing to edit, so the field stays empty.
            if (!h.key || h.field !== textField) { textField.value = ''; return; }
            h.compositionPending = false;
            h.imeNeedsDomReset = false;
            clearImeHardReset(h);
            const wasSoftReset = h.imeSoftReset;
            if (!event.isComposing) h.imeSoftReset = false;
            else if (h.imeSoftReset && textField.value !== h.domValue) { h.composing = true; h.imeSoftReset = false; }
            const isPreedit = h.composing || event.isComposing;
            const inputType = event.inputType ?? '';
            if (isPreedit) {
                if (typeof event.data === 'string'
                    && (inputType === 'insertCompositionText' || !h.composition || wasSoftReset || event.data === '')) {
                    h.composition = normalizeTextarea(event.data).dom;
                } else if (inputType === 'deleteCompositionText') {
                    h.composition = '';
                }
            }
            if (!isPreedit && h.compositionJustEnded && inputType === 'insertFromComposition' && textField.value === h.domValue) return;
            const hasData = typeof event.data === 'string' && event.data.length > 0;
            const isInsert = inputType === 'insertText' || inputType === 'insertFromPaste'
                || inputType === 'insertFromPasteAsQuotation' || inputType === 'insertReplacementText'
                || inputType === 'insertFromComposition' || inputType === 'insertFromDrop'
                || inputType === 'insertFromYank';
            changed(textField, isPreedit, isPreedit ? hasData : (isInsert || hasData));
        });
        listen(textField, 'compositionstart', () => {
            if ((h.key && h.field === textField) || isAppImeField(textField)) {
                h.composing = true;
                h.imeSoftReset = false;
                h.imeNeedsDomReset = false;
                clearImeHardReset(h);
                h.composition = '';
                h.compositionPending = false;
                h.compositionJustEnded = false;
                h.compositionGen += 1;
                clearPreeditState(h);
                if (h.key && h.field === textField && textField.value === h.domValue
                    && !(h.clamped && h.selection && h.selection[0] < h.selection[1])
                    && typeof textField.selectionStart === 'number'
                    && typeof textField.selectionEnd === 'number') {
                    const len = h.domValue.length;
                    const lo = Math.max(0, Math.min(len, Math.min(textField.selectionStart, textField.selectionEnd)));
                    const hi = Math.max(lo, Math.min(len, Math.max(textField.selectionStart, textField.selectionEnd)));
                    const s0 = boundary(h.domValue, lo, false);
                    const s1 = lo === hi ? s0 : boundary(h.domValue, hi, true);
                    h.compRange = [s0, s1];
                }
                h.appImePending = false;
                h.appImePreedit = isAppImeField(textField) ? '' : null;
                h.appImeJustEnded = false;
            }
        });
        listen(textField, 'compositionupdate', event => {
            if (isAppImeField(textField)) {
                if (!h.composing) h.appImePreedit = '';
                h.composing = true;
                h.composition = event.data ?? '';
                h.appImePending = true;
                queueMicrotask(() => {
                    if (!h.disposed && h.composing && h.appImePending && isAppImeField(textField)) {
                        h.appImePending = false;
                        const p = readAppImePreedit(textField, h.composition);
                        emitAppImePreedit(p.text, p.start, p.end);
                    }
                });
                return;
            }
            if (!h.key || h.field !== textField) return;
            h.imeNeedsDomReset = false;
            clearImeHardReset(h);
            h.composition = event.data ?? '';
            // Re-arm once if cancelIme cleared h.composing mid-session on the same snapshot.
            if (h.composition && h.imeSoftReset) { h.composing = true; h.imeSoftReset = false; }
            h.compositionPending = true;
            const gen = ++h.compositionGen;
            queueMicrotask(() => {
                if (!h.disposed && h.composing && h.compositionPending && h.compositionGen === gen && h.key && h.field === textField) {
                    h.compositionPending = false;
                    changed(textField, true);
                }
            });
        });
        listen(textField, 'compositionend', event => {
            if (isAppImeField(textField)) {
                const committed = typeof event?.data === 'string' ? event.data : textField.value;
                h.composing = false;
                h.composition = '';
                clearPreeditState(h);
                h.appImePending = false;
                textField.value = '';
                h.appImeJustEnded = true;
                queueMicrotask(() => { h.appImeJustEnded = false; });
                if (committed) {
                    h.appImePreedit = null;
                    send({ kind: 'ime', phase: 'commit', text: committed });
                } else {
                    emitAppImePreedit('', 0, 0);
                }
                return;
            }
            if (!h.key || h.field !== textField) {
                if (h.field === textField) {
                    h.composing = false; h.imeSoftReset = false; h.imeNeedsDomReset = false; clearImeHardReset(h); h.composition = '';
                    h.compositionPending = false; h.compositionJustEnded = false; h.compositionGen += 1;
                    clearPreeditState(h);
                }
                if (!h.key) textField.value = '';
                return;
            }
            h.compositionPending = false;
            h.compositionGen += 1;
            h.imeNeedsDomReset = false;
            if (!h.composing && h.imeHardResetGen !== 0 && h.imeHardResetGen === h.syncGen
                && (h.syncing || textField.value === h.domValue)) {
                if (!h.syncing) {
                    clearImeHardResetPending(h);
                    reselect(h);
                }
                return;
            }
            clearImeHardReset(h);
            const syncBefore = h.syncGen;
            const committed = typeof event?.data === 'string' ? normalizeTextarea(event.data).dom : '';
            const prevSel = h.selection;
            const committedMatchesMirror = committed.length > 0 && !!prevSel && prevSel[0] < prevSel[1]
                && committed === h.domValue.slice(prevSel[0], prevSel[1]);
            const cancel = h.clamped && textField.value === h.domValue && !committedMatchesMirror;
            changed(textField, false, committedMatchesMirror, cancel);
            h.composing = false; h.imeSoftReset = false; h.imeNeedsDomReset = false; clearImeHardReset(h); h.composition = '';
            clearPreeditState(h);
            if (cancel && h.clamped && textField.value === h.domValue) reselect(h);
            if (!h.disposed && h.syncGen === syncBefore) send({ kind: 'sync' });
            if (!h.disposed && h.key && h.field === textField) {
                const endGen = ++h.compositionGen;
                h.compositionJustEnded = true;
                queueMicrotask(() => {
                    if (h.compositionGen === endGen) h.compositionJustEnded = false;
                });
            }
        });
        listen(textField, 'compositioncancel', () => {
            if (isAppImeField(textField)) {
                const was = h.composing || h.appImePreedit !== null;
                h.composing = false;
                h.composition = '';
                clearPreeditState(h);
                h.appImePending = false;
                h.compositionGen += 1;
                textField.value = '';
                if (was) {
                    h.appImeJustEnded = true;
                    queueMicrotask(() => { h.appImeJustEnded = false; });
                    emitAppImePreedit('', 0, 0);
                }
                return;
            }
            if (!h.key || h.field !== textField) {
                if (h.field === textField) {
                    h.composing = false; h.imeSoftReset = false; h.imeNeedsDomReset = false; clearImeHardReset(h); h.composition = '';
                    h.compositionPending = false; h.compositionJustEnded = false; h.compositionGen += 1;
                    clearPreeditState(h);
                }
                if (!h.key) textField.value = '';
                return;
            }
            const was = h.composing;
            h.composing = false;
            h.imeSoftReset = false;
            h.imeNeedsDomReset = false;
            clearImeHardReset(h);
            h.composition = '';
            h.compositionPending = false;
            h.compositionJustEnded = false;
            h.compositionGen += 1;
            clearPreeditState(h);
            if (!was) return;
            if (textField.value !== h.domValue) textField.value = h.domValue;
            reselect(h);
            const [rawStart, rawEnd, dir] = h.selection ?? [h.domValue.length, h.domValue.length, 'forward'];
            const start = domToRaw(rawStart, h.crlfs);
            const end = domToRaw(rawEnd, h.crlfs);
            const backward = dir === 'backward';
            send({ kind: 'preedit', key: h.key, base: h.base, expected: h.value,
                start, end, text: '', anchor: backward ? end : start, focus: backward ? start : end });
            send({ kind: 'sync' });
        });
        listen(textField, 'select', () => onSelectionEvent(textField));
        listen(textField, 'selectionchange', () => onSelectionEvent(textField));
    }
    listen(document, 'selectionchange', () => {
        if (h.field === textarea || h.field === input) onSelectionEvent(h.field);
    });
    listen(password, 'input', event => {
        if (h.field !== password) {
            const text = password.value;
            password.value = '';
            if (h.peerKey && h.peerSecure) send({ kind: 'autofill', key: h.peerKey, text, secure: true });
            return;
        }
        passwordInput(event, password, h.key, send);
    });
    const isInsideNode = (root, target) => {
        if (!root || !target) return false;
        if (target === root) return true;
        if (typeof root.contains === 'function') {
            try { if (root.contains(target)) return true; } catch {}
        }
        let cur = target.parentNode ?? target.parentElement;
        while (cur) {
            if (cur === root) return true;
            cur = cur.parentNode ?? cur.parentElement;
        }
        return false;
    };
    const isEditableElement = target => {
        const el = target?.nodeType === 3 ? (target.parentElement ?? target.parentNode) : target;
        if (!el) return false;
        if (el === textarea || el === input || el === password || el._autoTextbox) return true;
        const tag = el.tagName;
        if (tag === 'INPUT' || tag === 'TEXTAREA') return true;
        let cur = el;
        while (cur && cur !== document) {
            if (cur.isContentEditable) return true;
            const ce = cur.getAttribute?.('contenteditable');
            if (ce !== null && ce !== undefined) return String(ce).toLowerCase() !== 'false';
            cur = cur.parentElement ?? cur.parentNode;
        }
        return false;
    };
    const deliverPaste = (event, isSecure) => {
        if (event.defaultPrevented || handledPastes.has(event)) return;
        // Suppress Linux middle-click primary-selection paste into the hidden IME field while
        // middle-click autoscroll is active or unwinding from its triggering/cancelling click.
        if (h.autoscroll || h.suppressMiddlePaste) {
            handledPastes.add(event);
            event.preventDefault();
            return;
        }
        handledPastes.add(event);
        event.preventDefault();
        const data = event.clipboardData;
        const text = data?.getData('text/plain') ?? '';
        // Files, images, and HTML go only to non-secure fields: skip sending an empty paste when
        // stripping them leaves no text so a password selection is not wiped.
        if (isSecure && !text && (data?.getData('text/html')
            || [...(data?.files ?? [])].some(Boolean)
            || [...(data?.items ?? [])].some(i => i?.kind === 'file'))) return;
        h.image = !isSecure ? findClipboardImageFile(data?.items, data?.files) : undefined;
        const files = !isSecure ? offerFiles(clipboardFiles(data)) : [];
        try {
            send({ kind: 'paste', text, html: !isSecure ? data?.getData('text/html') ?? '' : '', image: !!h.image, files }, () => settleFiles(files));
        } finally {
            if (h.syncing) queueMicrotask(() => { h.image = undefined; });
            else h.image = undefined;
        }
    };
    const ownsPaste = target => {
        const active = activeElementIn(h);
        if (active && active !== h.field && isEditableElement(active)) return false;
        if (isInsideNode(a11y, target)) return true;
        const activeOwned = active === h.field
            || active === canvas
            || isInsideNode(a11y, active)
            || (!embedded && !h.clickThroughEmpty && !h.preserveHostFocus
                && (active === document.body || active === document.documentElement || !active));
        if (isInsideNode(canvas, target) || (h.pick && isInsideNode(h.pick, target))) return activeOwned;
        if (target === document.body || target === document.documentElement || target === document) return activeOwned;
        return false;
    };
    const handleBridgePaste = event => {
        if (h.disposed || event.defaultPrevented || handledPastes.has(event)) return;
        if (!h.key && !isAppImeField(h.field)) return;
        const target = rawTarget(event);
        if (isEditableElement(target)) return;
        if (!ownsPaste(target)) return;
        deliverPaste(event, !!h.key && h.field === password);
    };
    for (const field of [textarea, input, password]) {
        const isSecure = field === password;
        for (const ev of ['pointerdown', 'mousedown', 'auxclick']) {
            listen(field, ev, event => {
                if (event.button === 1) {
                    event.preventDefault();
                    if (h.autoscroll) armMiddlePasteSuppression(h);
                }
            }, { capture: true });
        }
        listen(field, 'paste', event => {
            // Suppress Linux middle-click primary-selection paste into the hidden IME field while
            // middle-click autoscroll is active or unwinding from its triggering/cancelling click.
            if (h.autoscroll || h.suppressMiddlePaste) {
                handledPastes.add(event);
                event.preventDefault();
                return;
            }
            // Only a paste into a Rune field or active app-IME proxy is Rune's; the browser keeps the rest.
            if ((!h.key && !isAppImeField(field)) || field !== h.field) return;
            deliverPaste(event, isSecure);
        });
        listen(field, 'beforeinput', event => {
            if ((h.autoscroll || h.suppressMiddlePaste)
                && (event.inputType === 'insertFromPaste' || event.inputType === 'insertFromPasteAsQuotation')) {
                event.preventDefault();
                return;
            }
            if (h.key && field !== h.field) return;
            const appImeField = isAppImeField(field);
            const after = !h.key && !appImeField ? () => releaseProxyFocus(field) : undefined;
            if (event.inputType === 'historyUndo' || event.inputType === 'historyRedo') {
                event.preventDefault();
                if (!h.composing && !event.isComposing) {
                    const mac = isMac();
                    key('z', {
                        code: 'KeyZ',
                        metaKey: mac,
                        ctrlKey: !mac,
                        shiftKey: event.inputType === 'historyRedo',
                    }, after);
                }
            } else if (event.inputType === 'insertLineBreak' || event.inputType === 'insertParagraph') {
                event.preventDefault();
                if (!h.composing && !event.isComposing) key('Enter', { shiftKey: h.shift, code: 'Enter' }, after);
            } else if (isSecure && event.inputType.startsWith('delete')) {
                event.preventDefault();
                const forward = event.inputType.endsWith('Forward');
                key(forward ? 'Delete' : 'Backspace',
                    { altKey: event.inputType.includes('Word'), code: forward ? 'Delete' : 'Backspace' }, after);
            } else if (!h.key && !h.composing && !event.isComposing && event.inputType.startsWith('delete')) {
                event.preventDefault();
                const forward = event.inputType.endsWith('Forward');
                key(forward ? 'Delete' : 'Backspace',
                    { altKey: event.inputType.includes('Word'), code: forward ? 'Delete' : 'Backspace' }, after);
            } else if (appImeField && !h.composing && !event.isComposing
                && (event.inputType === 'insertText' || event.inputType === 'insertReplacementText')
                && typeof event.data === 'string' && event.data.length > 0 && event.cancelable !== false) {
                event.preventDefault();
                send({ kind: 'ime', phase: 'commit', text: event.data });
            } else if (!h.key && !appImeField && !h.composing && !event.isComposing && event.inputType === 'insertText' && event.data === ' ') {
                event.preventDefault();
                key(' ', { shiftKey: h.shift, code: 'Space' }, after);
            } else if (!isSecure && !h.composing && !event.isComposing && event.inputType.startsWith('delete')) {
                if (field.selectionStart === 0 && field.selectionEnd === 0 && event.inputType.endsWith('Backward')) {
                    event.preventDefault();
                    key('Backspace', { altKey: event.inputType.includes('Word'), code: 'Backspace' });
                } else if (field.selectionStart === field.value.length && field.selectionEnd === field.value.length
                    && event.inputType.endsWith('Forward')) {
                    event.preventDefault();
                    key('Delete', { altKey: event.inputType.includes('Word'), code: 'Delete' });
                }
            }
        });
        listen(field, 'keydown', event => {
            if (h.key && field !== h.field) return;
            h.shift = event.shiftKey;
            if (event.isComposing || h.composing || event.keyCode === 229) return;
            clearImeHardReset(h);
            const inField = !!h.key;
            const appImeField = isAppImeField(field);
            if (h.autoscroll) {
                if (MOD_KEYS.includes(event.key)) return;
                event.preventDefault();
                h.keyUsed = false;
                key(event.key, event, !inField && !appImeField ? () => releaseProxyFocus(field) : undefined);
                h.keyUsed = false;
                return;
            }
            // On Windows European layouts AltGr sets both ctrlKey and altKey; let those characters type.
            const chord = (event.metaKey || event.ctrlKey) && !event.getModifierState?.('AltGraph');
            const editing = [...FIELD_NAV_KEYS];
            if (!inField) {
                // A hidden proxy can still hold DOM focus for a turn after Rune focus leaves text
                // (including an inactive <input> or password proxy after h.field resets). There
                // Space and editing keys are control keys, not text input for a mirrored field.
                editing.push(' ', 'Backspace', 'Delete', 'Insert', 'ContextMenu', 'PrintScreen', 'CapsLock', 'NumLock', 'ScrollLock', 'ModeChange', 'GroupNext', 'Pause');
            } else if (isSecure) {
                editing.push('Backspace', 'Delete');
            } else {
                // At either boundary with nothing selected, the browser deletes nothing and fires
                // no `input` event, so forward Backspace or Delete as a key as native platforms
                // and password fields do.
                if (h.clamped) {
                    editing.push('Backspace', 'Delete');
                } else {
                    if (field.selectionStart === 0 && field.selectionEnd === 0) editing.push('Backspace');
                    if (field.selectionStart === field.value.length && field.selectionEnd === field.value.length) editing.push('Delete');
                }
            }
            // Forward function keys other than F5/F12 (which stay browser-reserved on fields) so
            // focused fields receive them as canvas focus does; outside fields, browserShortcut
            // leaves unhandled function keys un-prevented unless Rune consumes them.
            const functionKey = FUNCTION_KEY.test(event.key) && event.key !== 'F5' && event.key !== 'F12';
            const mediaKey = h.mediaKeys && MEDIA_KEYS.includes(event.key);
            const browserNavKey = BROWSER_NAV_KEYS.includes(event.key);
            // When no Rune text field is active, single printable characters are control/shortcut
            // keys (matching canvas focus) rather than text input for the hidden proxy.
            const printableKey = !inField && !chord && typeof event.key === 'string'
                && Array.from(event.key).length === 1 && !/[\u0000-\u001f\u007f-\u009f]/.test(event.key);
            if ((inField || appImeField) && isPasteKeyChord(event)) {
                clearMiddlePasteSuppression(h);
            }
            if (!chord && !functionKey && !mediaKey && !browserNavKey && !printableKey && !editing.includes(event.key)) return;
            if ((inField || appImeField) && isPasteKeyChord(event)) return;
            if (isMacFieldControlArrow(event, inField) && !isSecure && !h.clamped
                && field.value === h.domValue && activeElementIn(h) === field) return;
            // Browser-reserved chords and non-built-in macOS Control chords in active text fields
            // stay un-prevented unless a Rune handler consumes them synchronously (signaled via
            // `syncKey`), while other text-editing chords always preventDefault.
            const browser = browserShortcut(event, inField);
            const deferTabPrevent = h.preserveHostFocus && event.key === 'Tab' && !event.ctrlKey && !event.metaKey && !event.altKey;
            const deferMacCtrl = isMacFieldControlChord(event, inField);
            if (!browser && !deferTabPrevent && !deferMacCtrl) event.preventDefault();
            h.keyUsed = false;
            h.tabExiting = false;
            key(event.key, event, !inField && !appImeField ? () => releaseProxyFocus(field) : undefined);
            const used = h.keyUsed;
            const tabExited = h.tabExiting;
            h.keyUsed = false;
            h.tabExiting = false;
            if (deferTabPrevent) {
                if (used) {
                    event.preventDefault();
                } else if (tabExited) {
                    if (activeElementIn(h) !== h.canvas) handOffCanvasTabExit(h, field);
                    else suspendBridgeSubtreesForTabExit(h);
                    return;
                } else if (inField || appImeField || h.runeFocused) {
                    event.preventDefault();
                }
            }
            if (deferMacCtrl && used) event.preventDefault();
            if (h.preserveHostFocus && !used && !h.composing && event.key === 'Escape' && !event.ctrlKey && !event.metaKey && !event.altKey) {
                h.keyUsed = false;
                if (h.key) send({ kind: 'field_blur', key: h.key, escape: true });
                else if (h.runeFocused) send({ kind: 'canvas_blur', escape: true });
                const redirected = h.keyUsed;
                h.keyUsed = false;
                if (redirected) event.preventDefault();
                else releaseHostFocus(h, field);
                return;
            }
            if (browser && shouldPreventKeydown(event, inField, used, h.copyText)) event.preventDefault();
        });
        listen(field, 'keyup', event => { h.shift = event.shiftKey; });
        listen(field, 'focus', () => {
            if (!h.disposed && field === h.field && (h.key || isAppImeField(field))) {
                h.focusGen += 1;
                h.domFocused = true;
                h.pendingFieldBlur = false;
                cancelReconcile();
                if (isAppImeField(field)) setAppImeEnabled(true);
            }
        });
        const isTempClipboard = event => !!event?.relatedTarget?.hasAttribute?.('data-rune-clipboard');
        const onFieldLostFocus = event => {
            if (h.disposed || h.syncing || field !== h.field || isTempClipboard(event)) return;
            h.imeSoftReset = false;
            h.imeNeedsDomReset = false;
            clearImeHardReset(h);
            clearPreeditState(h);
            if (!h.key) {
                if (isAppImeField(field) && h.domFocused) {
                    const gen = h.focusGen;
                    queueMicrotask(() => {
                        if (h.disposed || h.syncing || !isAppImeField(field) || h.focusGen !== gen) return;
                        if (activeElementIn(h) === textarea) return;
                        h.domFocused = false;
                        h.composing = false;
                        h.composition = '';
                        h.appImePending = false;
                        h.appImePreedit = null;
                        textarea.value = '';
                        setAppImeEnabled(false);
                    });
                }
                return;
            }
            h.pendingFieldBlur = true;
            queueMicrotask(checkFieldBlur);
        };
        listen(field, 'blur', event => {
            if (isTempClipboard(event)) return;
            h.shift = false;
            if (!h.syncing && !ownsFocusTarget(h, blurTarget(h, event, field))) clearMods();
            onFieldLostFocus(event);
        });
        listen(field, 'focusout', onFieldLostFocus);
    }
    // When a Rune field or app-IME proxy is active, `keydown` leaves paste chords un-prevented so
    // the browser fires a native `paste` event without `clipboard-read`. When DOM focus or a
    // selection sits on the canvas, document, or a mirrored a11y `<button>`/`<p>` rather than the
    // hidden field (including `Edit › Paste`), catch those non-editable pastes on `a11y` and
    // `document` through the shared delivery path while leaving native inputs and other islands alone.
    listen(a11y, 'keydown', event => {
        if (h.disposed || h.syncing || h.autoscroll || event.isComposing || event.keyCode === 229) return;
        if ((!h.key && !isAppImeField(h.field)) || isEditableElement(rawTarget(event))) return;
        if (isPasteKeyChord(event)) clearMiddlePasteSuppression(h);
    });
    listen(a11y, 'paste', handleBridgePaste);
    listen(document, 'paste', handleBridgePaste);
    const handleFieldClipboard = (event, cut) => {
        if (!h.clamped || !h.key || h.field === h.password || !event.clipboardData) return false;
        if (event.target?.hasAttribute?.('data-rune-clipboard')) return false;
        if (activeElementIn(h) !== h.field) return false;
        h.fieldCopyText = null;
        send({ kind: cut ? 'field_cut' : 'field_copy', key: h.key });
        const text = h.fieldCopyText;
        h.fieldCopyText = null;
        if (typeof text !== 'string' || text.length === 0) return false;
        event.preventDefault();
        event.clipboardData.setData('text/plain', text);
        return true;
    };
    // Synchronous copy support for read-only `El::selectable` selections (`Edit › Copy` / ⌘C),
    // and clamped focused-field mirrors (`Edit › Copy` / `Edit › Cut` / `execCommand`).
    listen(document, 'copy', event => {
        if (handleFieldClipboard(event, false)) return;
        if (event.target?.hasAttribute?.('data-rune-clipboard')) return;
        const active = activeElementIn(h);
        const ownsCopy = active === canvas
            || (h.appIme && active === textarea)
            || (active instanceof Node && a11y.contains(active))
            || (!embedded && !h.clickThroughEmpty && !h.preserveHostFocus && active === document.body);
        if (!h.key && h.copyText && event.clipboardData && ownsCopy) {
            event.preventDefault();
            event.clipboardData.setData('text/plain', h.copyText);
        }
    });
    listen(document, 'cut', event => {
        handleFieldClipboard(event, true);
    });
    // File drags and drops over the canvas (or mirrored a11y layer) route first to hit-tested
    // Rune `El::on_drop_file_handles` targets (with hover/move/feedback), falling back to
    // focused text-field paste (#2157) only when no Rune drop target claims the drop.
    // Elsewhere preventDefault keeps the browser from navigating away to open the file.
    const hasDragType = (dt, kind) => {
        const types = dt?.types;
        if (!types) return false;
        if (typeof types.includes === 'function' && types.includes(kind)) return true;
        if (typeof types.contains === 'function' && types.contains(kind)) return true;
        if (typeof types[Symbol.iterator] === 'function' && Array.from(types).includes(kind)) return true;
        return false;
    };
    const hasDraggedFiles = event =>
        hasDragType(event.dataTransfer, 'Files') || (event.dataTransfer?.files?.length ?? 0) > 0;
    const hasDraggedText = event => hasDragType(event.dataTransfer, 'text/plain');
    const dragPoint = event => {
        if (!Number.isFinite(event.clientX) || !Number.isFinite(event.clientY)) return null;
        if (page) return { x: event.clientX, y: event.clientY };
        const r = canvas.getBoundingClientRect?.() ?? { left: 0, top: 0 };
        return { x: event.clientX - r.left, y: event.clientY - r.top };
    };
    const dragMeta = event => ({
        shift: !!event.shiftKey,
        ctrl: !!event.ctrlKey,
        alt: !!event.altKey,
        meta: !!event.metaKey,
        allowed: String(event.dataTransfer?.effectAllowed || 'all'),
    });
    const isDropSurface = target =>
        target === canvas || target === a11y || (typeof Node !== 'undefined' && target instanceof Node && a11y.contains(target));
    const onFileDragOver = event => {
        if (hasDraggedFiles(event)) {
            event.preventDefault();
            h.fileDragActive = true;
            h.dropEffect = '';
            const pt = dragPoint(event);
            const payload = { kind: 'file_drag_over', ...dragMeta(event) };
            if (pt) { payload.x = pt.x; payload.y = pt.y; }
            send(payload);
            const effect = h.dropEffect;
            h.dropEffect = '';
            if (effect && effect !== 'none') {
                event.dataTransfer.dropEffect = effect;
            } else {
                event.dataTransfer.dropEffect = h.key ? 'copy' : 'none';
            }
            return;
        }
        if (!hasDraggedText(event)) return;
        h.fileDragActive = true;
        h.dropEffect = '';
        const pt = dragPoint(event);
        const payload = { kind: 'text_drag_over', ...dragMeta(event) };
        if (pt) { payload.x = pt.x; payload.y = pt.y; }
        send(payload);
        const effect = h.dropEffect;
        h.dropEffect = '';
        if (effect && effect !== 'none') {
            event.preventDefault();
            event.dataTransfer.dropEffect = effect;
        }
    };
    const onFileDragLeave = event => {
        if (!h.fileDragActive || isDropSurface(event.relatedTarget)) return;
        h.fileDragActive = false;
        send({ kind: 'file_drag_leave' });
    };
    const onFileDrop = async event => {
        const fileList = event.dataTransfer?.files;
        const file = fileList?.[0];
        if (!file) {
            if (hasDraggedText(event)) {
                const droppedText = event.dataTransfer?.getData?.('text/plain') ?? '';
                h.fileDragActive = false;
                if (!droppedText) {
                    send({ kind: 'file_drag_leave' });
                    return;
                }
                h.dropClaimed = false;
                const pt = dragPoint(event);
                const payload = { kind: 'text_drop', text: droppedText, ...dragMeta(event) };
                if (pt) { payload.x = pt.x; payload.y = pt.y; }
                send(payload);
                const claimed = h.dropClaimed;
                h.dropClaimed = false;
                if (claimed) event.preventDefault();
                return;
            }
            if (h.fileDragActive) {
                h.fileDragActive = false;
                send({ kind: 'file_drag_leave' });
            }
            return;
        }
        event.preventDefault();
        h.fileDragActive = false;
        // Snapshot the `FileList` synchronously before any `await` (browsers clear it once `drop` yields).
        const rawFiles = [...fileList].slice(0, MAX_DROP_FILES);
        const dropped = offerPickedFiles(rawFiles.map(f => ({
            kind: 'read',
            file: f,
            name: f.name ?? '',
            type: f.type ?? '',
            size: typeof f.size === 'number' ? f.size : undefined,
        })));
        h.dropClaimed = false;
        const pt = dragPoint(event);
        const payload = { kind: 'file_drop', files: dropped, ...dragMeta(event) };
        if (pt) { payload.x = pt.x; payload.y = pt.y; }
        send(payload, () => settlePickedFiles(dropped));
        const claimed = h.dropClaimed;
        h.dropClaimed = false;
        if (claimed || !h.key) return;
        // No Rune drop target claimed the drop: fall back to pasting into the focused text field.
        const files = h.field === h.password ? [] : offerFiles(rawFiles);
        if (h.field !== h.password && isRasterImageType(file.type)) {
            h.image = file;
            try {
                send({ kind: 'paste', text: '', html: '', image: true, files }, () => settleFiles(files));
            } finally {
                if (h.syncing) queueMicrotask(() => { h.image = undefined; });
                else h.image = undefined;
            }
            return;
        }
        // Only a small text file is read as text; a bigger one arrives as a handle alone.
        const text = file.size <= MAX_DROP_TEXT && (file.type.startsWith('text/') || !file.type);
        let content = '';
        try { if (text) content = await file.text(); } catch { content = ''; }
        // Nothing to paste (a PDF dropped on a password field, say): leave the field as it is.
        if (!content && !files.length) return;
        send({ kind: 'paste', text: content, html: '', image: false, files }, () => settleFiles(files));
    };
    for (const target of [canvas, a11y]) {
        listen(target, 'dragenter', onFileDragOver);
        listen(target, 'dragover', onFileDragOver);
        listen(target, 'dragleave', onFileDragLeave);
        listen(target, 'drop', onFileDrop);
    }
    listen(canvas, 'pointerdown', event => event.preventDefault(), { capture: true });
    // WebKit on iOS 27 still fires a tap's compatibility mousedown to the canvas after a
    // prevented pointerdown; preventing it keeps the canvas's tabindex from taking focus
    // back from the hidden field that activate() just focused on pointerup.
    listen(canvas, 'mousedown', event => event.preventDefault(), { capture: true });
    // Suppress Linux middle-click auxclick default (primary-selection paste / navigation) on canvas.
    // Mirrored `a[href]` links sit above `canvas` in `a11y`, so middle-clicking links keeps working.
    listen(canvas, 'auxclick', event => { if (event.button === 1) event.preventDefault(); }, { capture: true });
    // While middle-click autoscroll is active, clicks landing on mirrored DOM elements dismiss
    // autoscroll instead of activating links, pasting primary selection, or starting native scroll.
    listen(a11y, 'pointerdown', event => {
        if (h.forwarding || !h.autoscroll || event.pointerType === 'touch') return;
        event.preventDefault();
        if (event.button === 1) {
            h.middleDownInAutoscroll = true;
            armMiddlePasteSuppression(h);
        }
        h.autoscrollSwallowPointerId = event.pointerId ?? 1;
        h.suppressLinkClickUntil = performance.now() + 500;
        forwardPointerToCanvas(h, 'pointerdown', event);
    }, { capture: true });
    listen(a11y, 'mousedown', event => {
        if (h.autoscroll || (event.button === 1 && h.suppressMiddlePaste)) event.preventDefault();
    }, { capture: true });
    listen(a11y, 'auxclick', event => {
        if (h.autoscroll || (event.button === 1 && h.suppressMiddlePaste)) event.preventDefault();
    }, { capture: true });
    // winit's web backend ignores pointercancel for mouse/pen and does not listen to
    // lostpointercapture; forward non-touch cancellations so held presses and drags never stick.
    listen(canvas, 'pointercancel', event => {
        if (event.pointerType !== 'touch') {
            if (sendFast) sendFast(FAST_POINTER_CANCEL, 0, 0, 0);
            else send({ kind: 'pointer_cancel', lost_capture: false });
        }
    }, { passive: true });
    listen(canvas, 'lostpointercapture', event => {
        if (event.pointerType !== 'touch') {
            if (sendFast) sendFast(FAST_POINTER_CANCEL, 1, 0, 0);
            else send({ kind: 'pointer_cancel', lost_capture: true });
        }
    }, { passive: true });
    listen(a11y, 'pointerleave', event => {
        if (event.pointerType !== 'touch' && event.relatedTarget !== canvas) {
            h.hoverClientX = NaN;
            h.hoverClientY = NaN;
            disarmLink(h);
            send({ kind: 'leave' });
        }
    }, { passive: true });
    listen(canvas, 'keydown', event => {
        if (h.disposed || h.syncing || h.autoscroll || event.isComposing || event.keyCode === 229) return;
        if ((!h.key && !isAppImeField(h.field)) || isEditableElement(rawTarget(event))) return;
        if (!isPrimaryPasteChord(event)) return;
        h.shift = event.shiftKey;
        clearMiddlePasteSuppression(h);
        // Stop before rune-window's bubble listener so the chord never triggers an async
        // `navigator.clipboard` read or double-pastes; leave default un-prevented so the browser
        // dispatches its synchronous `paste` event with `clipboardData`.
        event.stopImmediatePropagation?.();
    }, { capture: true });
    listen(canvas, 'keydown', event => {
        const used = h.keyUsed;
        const tabExited = h.tabExiting;
        h.keyUsed = false;
        h.tabExiting = false;
        if (page && !h.focused && SCROLL_KEYS.includes(event.key) && !event.metaKey && !event.ctrlKey) return;
        if (!h.mediaKeys && MEDIA_KEYS.includes(event.key)) return;
        if (h.preserveHostFocus && !used && !h.key && !h.appIme && typeof h.menu?.done !== 'function' && !event.ctrlKey && !event.metaKey && !event.altKey) {
            if (event.key === 'Escape') {
                h.keyUsed = false;
                if (h.runeFocused) send({ kind: 'canvas_blur', escape: true });
                const redirected = h.keyUsed;
                h.keyUsed = false;
                if (redirected) event.preventDefault();
                else releaseHostFocus(h, canvas);
                return;
            }
            if (event.key === 'Tab' && (!h.runeFocused || tabExited)) {
                suspendBridgeSubtreesForTabExit(h);
                return;
            }
        }
        if (shouldPreventKeydown(event, false, used, h.copyText)) event.preventDefault();
    });
    listen(canvas, 'blur', event => {
        if (h.disposed || h.syncing) return;
        if (!ownsFocusTarget(h, blurTarget(h, event, canvas))) clearMods();
    });
    if (h.preserveHostFocus) {
        listen(canvas, 'focus', event => {
            if (h.disposed) return;
            const tabDir = h.pendingHostTabDir;
            clearPendingHostTab();
            if (h.suppressTabEnter || h.syncing) return;
            restoreBridgeSubtreesAfterTabExit(h);
            rememberHostFocus(h, event?.relatedTarget);
            if (h.runeFocused || h.key || h.appIme || typeof h.menu?.done === 'function') return;
            let backward = null;
            if (tabDir === 'forward') {
                backward = false;
            } else if (tabDir === 'backward') {
                backward = true;
            } else if ((event?.relatedTarget ?? null) === null && typeof canvas.matches === 'function') {
                try {
                    if (canvas.matches(':focus-visible')) backward = !!h.shift;
                } catch {}
            }
            if (backward !== null) {
                send({ kind: 'tab_enter', backward });
            }
        });
        listen(canvas, 'blur', event => {
            if (h.disposed || h.syncing) return;
            const related = event?.relatedTarget;
            if (ownsFocusTarget(h, related)) return;
            queueMicrotask(() => {
                if (h.disposed || h.syncing) return;
                if (typeof document.hasFocus === 'function' && !document.hasFocus()) return;
                const active = activeElementIn(h);
                if (ownsFocusTarget(h, active)) return;
                if (active && active !== document.body && active !== document.documentElement) h.priorHostFocus = null;
                if (h.runeFocused && !h.key && !h.appIme && typeof h.menu?.done !== 'function') {
                    send({ kind: 'canvas_blur' });
                }
            });
        });
    }
    if (embedded && !page) {
        listen(window, 'scroll', () => { if (!h.disposed && (h.key || h.appIme) && h.caret && !h.fieldArmed) placeCaretFields(h); }, { passive: true });
        listen(window, 'resize', () => { if (!h.disposed) syncEmbeddedMirrorBox(h); }, { passive: true });
        const ResizeObs = window?.ResizeObserver ?? globalThis.ResizeObserver;
        if (typeof ResizeObs === 'function' && canvasParentContainer(canvas)) {
            h.canvasObserver = new ResizeObs(() => {
                if (!h.disposed) {
                    syncEmbeddedMirrorBox(h);
                    if (h.clickThroughEmpty) updateClickThrough(h, false);
                }
            });
            h.canvasObserver.observe(canvas);
        }
        syncEmbeddedMirrorBox(h);
    }
    if (!embedded && !page) {
        listen(window, 'scroll', () => {
            if (!h.disposed) resetAppScrollDrift(h);
        }, { passive: true });
        const vv = window.visualViewport;
        if (typeof vv?.addEventListener === 'function') {
            const onVisualViewport = () => {
                if (!h.disposed) resetAppScrollDrift(h);
            };
            listen(vv, 'resize', onVisualViewport, { passive: true });
            listen(vv, 'scroll', onVisualViewport, { passive: true });
        }
    }
    if (page) {
        const scrolled = () => {
            h.lastScrollAt = performance.now();
            if (!h.presented) keepPageCanvasInView(h);
            if ((h.key || h.appIme) && h.caret && !h.fieldArmed) placeCaretFields(h);
            if (sendFast) sendFast(FAST_SCROLL, 0, window.scrollY, 0);
            else send({ kind: 'scroll', y: window.scrollY });
        };
        keepPageCanvasInView(h);
        listen(window, 'scroll', scrolled, { passive: true });
        // A finger down or a page still coasting moves the export's layout under the reader; the
        // swap to the live mirror waits for it (see `dropStatic`).
        listen(window, 'touchstart', () => { h.touchDown = true; deferStatic(h); }, { passive: true });
        listen(window, 'touchend', () => { h.touchDown = false; deferStatic(h); }, { passive: true });
        listen(window, 'touchcancel', () => { h.touchDown = false; deferStatic(h); }, { passive: true });
        listen(a11y, 'click', event => { consumeSuppressedClick(h, event); }, { capture: true });
        // Mirrored text and links take the pointer from the canvas; hover still reaches Rune.
        listen(a11y, 'pointermove', event => {
            if (event.pointerType !== 'touch') {
                if (sendFast) sendFast(FAST_HOVER, 0, event.clientX, event.clientY);
                else send({ kind: 'hover', x: event.clientX, y: event.clientY });
            }
        }, { passive: true });
        queueMicrotask(() => { if (!h.disposed) scrolled(); });
    }
    // winit's web backend drops WheelEvent.DOM_DELTA_PAGE (deltaMode === 2); forward page
    // deltas to Rune before checking wheelUsed / preventDefault.
    const forwardPageWheel = event => {
        if (event.deltaMode !== 2) return;
        h.wheelUsed = null;
        const payload = {
            kind: 'wheel_page',
            dx: -event.deltaX,
            dy: -event.deltaY,
            shift: event.shiftKey,
            ctrl: event.ctrlKey,
            alt: event.altKey,
            meta: event.metaKey,
        };
        const [x, y] = wheelCanvasPoint(canvas, event);
        if (Number.isFinite(x) && Number.isFinite(y)) {
            payload.x = x;
            payload.y = y;
        }
        send(payload);
    };
    // Capture raw `DOM_DELTA_PIXEL` / `DOM_DELTA_LINE` `WheelEvent` metadata (`deltaMode`,
    // `deltaX`, `deltaY`, `wheelDeltaX`, `wheelDeltaY`, and canvas-relative `x`, `y`)
    // synchronously in a bounded FIFO queue before winit's
    // bubble-phase canvas listener runs or queues the wheel while its runner is busy.
    // Entries start unreached and are evicted if bubble never runs (e.g. capture-phase
    // `stopImmediatePropagation()` before winit saw the event).
    listen(canvas, 'wheel', event => {
        if (h.syntheticGestureWheel) return;
        h.wheelUsed = null;
        const source = h.forwardedWheelSource;
        h.forwardedWheelSource = null;
        // Suppress Safari's concurrent Ctrl+wheel directly at DOM capture while trackpad
        // GestureEvent forwarding is active so winit never buffers a duplicate pinch wheel.
        if (h.gesture.kind === 'forwarding' && event.ctrlKey && !event.altKey) {
            event.preventDefault();
            event.stopImmediatePropagation?.();
            return;
        }
        recordWheelMeta(h, source ?? event, event);
    }, { capture: true, passive: fitHeight });
    if (!fitHeight) {
        // Rune hears each wheel first (winit's listener is older, and DOM_DELTA_PAGE runs via
        // `forwardPageWheel` above) and reports whether it claimed the gesture (`syncWheel`).
        // Unclaimed Ctrl+wheel stays with browser zoom; unclaimed scroll/swipes (`used === false`)
        // stay with the browser (e.g. sideways trackpad Back/Forward navigation).
        listen(canvas, 'wheel', event => {
            if (h.syntheticGestureWheel) return;
            markWheelMetaReached(h, event);
            forwardPageWheel(event);
            const used = h.wheelUsed;
            h.wheelUsed = null;
            if (h.clickThroughEmpty && !h.forwarding) {
                if (Number.isFinite(event.clientX) && Number.isFinite(event.clientY)) {
                    h.ctClientX = event.clientX;
                    h.ctClientY = event.clientY;
                }
                if (!clickThroughMustCapture(h) && !clickThroughPointHits(h, event.clientX, event.clientY)) {
                    setClickThroughIntercept(h, false, false, false);
                    return;
                }
            }
            if (event.ctrlKey && !event.altKey && used !== true && h.gesture.kind !== 'forwarding') return;
            if (used === false) return;
            event.preventDefault();
        }, { passive: false });
        // Safari/WebKit trackpad and touchscreen pinch/rotation: leave browser zoom alone in
        // document mode, outside Rune's elements, and whenever no Rune `on_magnify` or `on_rotate`
        // handler lies under the gesture point (`syncGesture`). Trackpad gestures (no active
        // touchscreen contacts) forward incremental scale & counterclockwise rotation deltas and
        // Began/Changed/Ended phases to Rust while suppressing Safari's duplicate `Ctrl+wheel`.
        if (!page) {
            listen(document, 'gesturestart', event => {
                if (stepGesture({ kind: 'start', target: event.target, domEvent: event })) event.preventDefault();
            }, { passive: false });
            listen(document, 'gesturechange', event => {
                if (stepGesture({ kind: 'change', target: event.target, domEvent: event })) event.preventDefault();
            }, { passive: false });
            listen(document, 'gestureend', event => {
                stepGesture({ kind: 'end', domEvent: event });
            }, { passive: true });
        }
    } else {
        listen(canvas, 'wheel', event => {
            if (h.syntheticGestureWheel) return;
            markWheelMetaReached(h, event);
            forwardPageWheel(event);
        }, { passive: true });
    }
    if (!page && !embedded) {
        // Printing prints what's on screen (the canvas, and the mirror's text over it, which the
        // PDF keeps selectable), fitted to the paper's width rather than cut off at its edge.
        const style = document.createElement('style');
        style.textContent = '@media print{canvas,[data-rune-web-images],[data-rune-a11y],[data-rune-focus-container],[data-rune-native-views],[data-rune-native-views-under]{transform:scale(var(--rune-print-scale,1));transform-origin:0 0}}';
        document.head.append(style);
        listen(window, 'beforeprint', () => {
            // An A4 or Letter page's printable width at the browser's default margins, in CSS pixels.
            document.documentElement.style.setProperty('--rune-print-scale', String(Math.min(1, 718 / (window?.innerWidth ?? globalThis.innerWidth))));
        });
        h.listeners.push(() => style.remove());
    }
    const mac = isMac();
    const isSecondaryPress = event => event.button === 2 || (mac && event.button === 0 && event.ctrlKey);
    if (!page) {
        // Flush any deferred scroll or pending idle mirror update immediately when assistive
        // tech or a browser consumer asks: focus inside the mirror, print, or Find-in-page.
        const flushA11y = () => {
            if (sendFast) sendFast(FAST_A11Y_FLUSH, 0, 0, 0);
            else send({ kind: 'a11y_flush' });
        };
        listen(a11y, 'focusin', flushA11y);
        listen(window, 'beforeprint', flushA11y);
        listen(window, 'keydown', event => {
            const chord = (event.metaKey || event.ctrlKey) && !event.altKey && !event.getModifierState?.('AltGraph');
            if (chord && event.key?.toLowerCase() === 'f' && (!embedded || ownsTarget(event.target))) {
                flushA11y();
            }
        }, { capture: true, passive: true });
        // A web link takes the pointer while it's over it, as a page's would: the status bar
        // shows where it goes, and middle-click, Ctrl+click and its own menu open it.
        listen(canvas, 'pointermove', event => {
            if (event.pointerType === 'touch') return;
            h.hoverClientX = event.clientX;
            h.hoverClientY = event.clientY;
            if (event.buttons || h.autoscroll) return;
            const a = linkAt(h, event.clientX, event.clientY);
            if (a && a !== h.hoverLink) armLink(h, a);
        }, { passive: true });
        // The pointer over a link (or anything else of the mirror's that took it) still hovers Rune,
        // and an active touch forwarded from an armed link continues reaching the canvas.
        listen(a11y, 'pointermove', event => {
            if (event.pointerType !== 'touch') {
                h.hoverClientX = event.clientX;
                h.hoverClientY = event.clientY;
                const r = canvas.getBoundingClientRect();
                const hx = event.clientX - r.left;
                const hy = event.clientY - r.top;
                if (sendFast) sendFast(FAST_HOVER, 0, hx, hy);
                else send({ kind: 'hover', x: hx, y: hy });
            } else if (h.a11yTouchId === event.pointerId) {
                forwardPointerToCanvas(h, 'pointermove', event);
            }
        }, { passive: true });
        // Wheel events (scroll and Ctrl+wheel trackpad pinch) over an armed external link or block
        // El::href forward to the canvas so scrolling never stalls under the pointer.
        listen(a11y, 'wheel', event => {
            if (h.forwarding) return;
            let r;
            if (Number.isFinite(event.clientX) && Number.isFinite(event.clientY)
                && (event.clientX !== h.hoverClientX || event.clientY !== h.hoverClientY)) {
                h.hoverClientX = event.clientX;
                h.hoverClientY = event.clientY;
                r = canvas.getBoundingClientRect();
                const hx = event.clientX - r.left;
                const hy = event.clientY - r.top;
                if (sendFast) sendFast(FAST_HOVER, 0, hx, hy);
                else send({ kind: 'hover', x: hx, y: hy });
            }
            forwardWheelToCanvas(h, event, r);
        }, { passive: false });
        // Block native HTML link-drag ghosts so a primary drag starting on an armed link promotes
        // into a Rune text-selection drag instead of cancelling pointer moves.
        listen(a11y, 'dragstart', event => event.preventDefault());
        listen(a11y, 'click', event => { consumeSuppressedClick(h, event); }, { capture: true });
        if (!fitHeight) {
            listen(a11y, 'touchstart', event => event.preventDefault(), { passive: false });
        }
        if (h.automation) {
            // When a non-textbox mirror control holds DOM focus in automation mode, forward
            // non-activation keys (Escape, Tab, arrows, shortcuts) to Rune while letting Enter/Space
            // keep native button/link click activation.
            listen(a11y, 'keydown', event => {
                if (h.disposed || h.syncing || event.target?._autoTextbox || event.isComposing || event.keyCode === 229) return;
                const tag = event.target?.tagName;
                if ((tag === 'BUTTON' || tag === 'A') && (event.key === 'Enter' || event.key === ' ') && !event.ctrlKey && !event.metaKey && !event.altKey) return;
                const chord = (event.metaKey || event.ctrlKey) && !event.getModifierState?.('AltGraph');
                const macShiftInsert = isMac() && !!event.shiftKey && !event.ctrlKey && !event.metaKey && !event.altKey && event.key === 'Insert';
                const nav = ['Escape', 'Tab', 'ArrowLeft', 'ArrowRight', 'ArrowUp', 'ArrowDown', 'Home', 'End', 'PageUp', 'PageDown'];
                if (!chord && !macShiftInsert && !nav.includes(event.key)) return;
                if (isAppImeField(h.field) ? isPasteKeyChord(event) : (h.key && isPrimaryPasteChord(event))) return;
                const browser = browserShortcut(event, false);
                if (!browser) event.preventDefault();
                h.keyUsed = false;
                key(event.key, event);
                const used = h.keyUsed;
                h.keyUsed = false;
                if (browser && shouldPreventKeydown(event, false, used, h.copyText)) event.preventDefault();
            });
        }
        const finishLinkDrag = (type, event) => {
            if (h.forwarding) return;
            const pid = event.pointerId ?? 1;
            if (h.automation && h.a11yPointers.has(pid)) {
                const entry = h.a11yPointers.get(pid);
                h.a11yPointers.delete(pid);
                if (type === 'pointerup' && entry.button === 0 && !entry.secondary) {
                    h.forwardedClick = { target: entry.target, at: performance.now(), active: false };
                } else if (type === 'pointercancel') {
                    h.forwardedClick = null;
                }
                if (event.target !== canvas) forwardPointerToCanvas(h, type, event);
                return;
            }
            if (event.pointerType === 'touch' && event.target === canvas && h.a11yTouchId === event.pointerId) {
                h.a11yTouchId = null;
            }
            if (!h.pendingLinkDrag || event.pointerId !== h.pendingLinkDrag.pointerId) return;
            const drag = h.pendingLinkDrag;
            h.pendingLinkDrag = null;
            if (!drag.active) return;
            h.suppressLinkClickUntil = performance.now() + 500;
            if (event.target !== canvas) forwardPointerToCanvas(h, type, event);
        };
        // Touch over an armed link forwards to the canvas (pan, tap, long-press); a plain primary
        // mouse press stays with the anchor for clicks (<= 4 px) and promotes to canvas on drag
        // (> 4 px) so text selection can start on a link without breaking browser link clicks.
        listen(a11y, 'pointerdown', event => {
            if (h.forwarding || (h.autoscrollSwallowPointerId !== null && h.autoscrollSwallowPointerId === (event.pointerId ?? 1))) return;
            if (event.pointerType === 'touch') {
                disarmLink(h);
                h.a11yTouchId = event.pointerId;
                if (!fitHeight) event.preventDefault();
                forwardPointerToCanvas(h, 'pointerdown', event);
                return;
            }
            const linkEl = h.automation ? ancestorTag(event.target, a11y, 'A') : null;
            const secondary = isSecondaryPress(event);
            if (h.automation && (!linkEl || secondary)) {
                const target = event.target;
                const isTextbox = !!target?._autoTextbox;
                if (!isTextbox && !secondary) event.preventDefault?.();
                const cx = event.clientX ?? 0;
                const cy = event.clientY ?? 0;
                if (cx !== h.hoverClientX || cy !== h.hoverClientY) {
                    h.hoverClientX = cx;
                    h.hoverClientY = cy;
                    forwardPointerToCanvas(h, 'pointermove', { ...snapshotPointer(event), button: -1, buttons: 0 });
                }
                const pid = event.pointerId ?? 1;
                h.a11yPointers.set(pid, { target, button: event.button ?? 0, secondary });
                if ((event.button ?? 0) === 0 && !secondary) {
                    h.forwardedClick = { target, at: performance.now(), active: true };
                } else {
                    h.forwardedClick = null;
                }
                forwardPointerToCanvas(h, 'pointerdown', event);
                return;
            }
            if (event.button === 0 && !event.ctrlKey && !event.metaKey && !event.shiftKey && !event.altKey) {
                h.suppressLinkClickUntil = 0;
                h.pendingLinkDrag = {
                    pointerId: event.pointerId,
                    startX: event.clientX,
                    startY: event.clientY,
                    down: snapshotPointer(event),
                    active: false,
                };
            }
        });
        listen(a11y, 'pointerup', event => {
            if (h.automation && h.a11yPointers.has(event.pointerId ?? 1)) {
                finishLinkDrag('pointerup', event);
                return;
            }
            if (event.pointerType === 'touch' && h.a11yTouchId === event.pointerId) {
                h.a11yTouchId = null;
                forwardPointerToCanvas(h, 'pointerup', event);
            }
        });
        listen(a11y, 'pointercancel', event => {
            if (h.automation && h.a11yPointers.has(event.pointerId ?? 1)) {
                finishLinkDrag('pointercancel', event);
                return;
            }
            if (event.pointerType === 'touch' && h.a11yTouchId === event.pointerId) {
                h.a11yTouchId = null;
                forwardPointerToCanvas(h, 'pointercancel', event);
            }
        });
        listen(window, 'pointermove', event => {
            if (h.forwarding) return;
            const pid = event.pointerId ?? 1;
            if (h.automation && h.a11yPointers.has(pid)) {
                if (event.target !== canvas) {
                    if (Number.isFinite(event.clientX)) h.hoverClientX = event.clientX;
                    if (Number.isFinite(event.clientY)) h.hoverClientY = event.clientY;
                    forwardPointerToCanvas(h, 'pointermove', { ...snapshotPointer(event), button: -1 });
                }
                return;
            }
            if (!h.pendingLinkDrag || event.pointerId !== h.pendingLinkDrag.pointerId) return;
            const drag = h.pendingLinkDrag;
            if (!drag.active) {
                if (Math.hypot(event.clientX - drag.startX, event.clientY - drag.startY) <= 4) return;
                drag.active = true;
                disarmLink(h);
                h.suppressLinkClickUntil = performance.now() + 500;
                forwardPointerToCanvas(h, 'pointerdown', drag.down);
                if (event.target !== canvas) forwardPointerToCanvas(h, 'pointermove', event);
            } else if (event.target !== canvas) {
                forwardPointerToCanvas(h, 'pointermove', event);
            }
        }, { capture: true, passive: true });
        listen(window, 'pointerup', event => finishLinkDrag('pointerup', event), { capture: true, passive: true });
        listen(window, 'pointercancel', event => finishLinkDrag('pointercancel', event), { capture: true, passive: true });
    }
    // Right-click (and Ctrl+click on macOS): Rune draws an element's own menu; anywhere else the
    // browser opens its own over what a page would have there (the selection, a link, text, a text
    // field), never the canvas's image menu; Shift+right-click always opens the browser's. Armed
    // before the menu's event, which on Windows and Linux follows the release; macOS's follows the
    // press, which Rune has just heard (`syncSecondary`).
    const armAt = event => {
        if (!isSecondaryPress(event) || event.pointerType === 'touch' || event.target !== canvas) return;
        if (armMenu(h, event.clientX, event.clientY, event.shiftKey)) send({ kind: 'secondary_browser' });
    };
    if (mac) listen(canvas, 'pointerdown', armAt);
    else listen(window, 'pointerup', armAt, { capture: true });
    listen(document, 'contextmenu', event => {
        const touchOrigin = event.target === canvas
            && h.activeTouchId !== null
            && event.button !== 2
            && (event.pointerType === 'touch' || event.pointerType === undefined || event.pointerType === '');
        if (touchOrigin) {
            event.preventDefault();
            const rawId = event.pointerId;
            const evId = normalizePointerId(rawId);
            const useEventId = Number.isFinite(evId) && ((rawId !== 0 && rawId !== -1) || h.activeTouchIds.has(evId));
            const id = useEventId ? evId : normalizePointerId(h.activeTouchId);
            send({ kind: 'touch_hold', id });
            return;
        }
        // When armMenu armed the browser's menu (h.menu === 'browser') and already abandoned Rune's
        // menu via secondary_browser, never suppress contextmenu even if Safari/Firefox on macOS
        // still resolved contextmenu's target to canvas.
        const onMirror = h.automation && !h.page && event.target && a11y.contains(event.target);
        if (h.menu === 'rune' || (h.menu !== 'browser' && (event.target === canvas || onMirror))) event.preventDefault();
        if (h.menu === 'rune') h.menu = '';
    }, { capture: true });
    for (const name of ['pointerdown', 'keydown', 'wheel']) {
        listen(window, name, event => { if (name !== 'pointerdown' || !isSecondaryPress(event)) disarmMenu(h); }, { capture: true, passive: true });
    }
    listen(document, 'visibilitychange', () => {
        if (h.disposed) return;
        if (document.visibilityState === 'visible') {
            if (h.keepAwakeWanted) requestWakeLock(h);
            reconcileKeyboardLock(h);
        } else {
            releaseKeyboardLock(h, 'inactive');
        }
    });
    if (ctEnabled) {
        listen(window, 'pointermove', event => {
            if (h.forwarding || h.disposed) return;
            const pid = event.pointerId;
            if (Number.isFinite(event.clientX) && Number.isFinite(event.clientY)) {
                h.ctClientX = event.clientX;
                h.ctClientY = event.clientY;
            }
            if (typeof pid === 'number' && h.ctCapturedPointers.has(pid)) {
                if (event.target !== canvas) {
                    event.preventDefault();
                    event.stopPropagation();
                    forwardPointerToCanvas(h, 'pointermove', event);
                }
                return;
            }
            const wasIntercepting = h.ctIntercepting;
            const hit = clickThroughMustCapture(h) || clickThroughPointHits(h, h.ctClientX, h.ctClientY);
            setClickThroughIntercept(h, hit, false, false);
            if (!wasIntercepting && hit && event.target !== canvas && !ownsTarget(event.target) && !isMenuTarget(h, event.target) && event.pointerType !== 'touch') {
                forwardPointerToCanvas(h, 'pointermove', event);
            } else if (wasIntercepting && !hit && event.pointerType !== 'touch') {
                if (event.target === canvas) {
                    queueMicrotask(() => {
                        if (!h.disposed && h.clickThroughEmpty && !h.ctIntercepting && !clickThroughMustCapture(h)) {
                            send({ kind: 'leave' });
                        }
                    });
                } else if (!ownsTarget(event.target) && !isMenuTarget(h, event.target)) {
                    send({ kind: 'leave' });
                }
            }
        }, { capture: true });
        listen(window, 'pointerdown', event => {
            if (h.forwarding || h.disposed) return;
            if (Number.isFinite(event.clientX) && Number.isFinite(event.clientY)) {
                h.ctClientX = event.clientX;
                h.ctClientY = event.clientY;
            }
            if (ownsTarget(event.target) || isMenuTarget(h, event.target)) {
                h.ctSuppressHostClickUntil = 0;
                if (ownsTarget(event.target)) setClickThroughIntercept(h, true, false, false);
                return;
            }
            if (!clickThroughPointHits(h, event.clientX, event.clientY)) {
                h.ctSuppressHostClickUntil = 0;
                updateClickThrough(h, false);
                return;
            }
            setClickThroughIntercept(h, true, true, false);
            const pid = typeof event.pointerId === 'number' ? event.pointerId : 1;
            h.ctCapturedPointers.add(pid);
            h.ctSuppressHostClickUntil = performance.now() + 500;
            event.preventDefault();
            event.stopPropagation();
            if (event.pointerType !== 'touch') {
                forwardPointerToCanvas(h, 'pointermove', { ...snapshotPointer(event), button: -1, buttons: 0 });
            }
            forwardPointerToCanvas(h, 'pointerdown', event);
        }, { capture: true });
        const onClickThroughPointerEnd = event => {
            if (h.forwarding || h.disposed) return;
            const pid = typeof event.pointerId === 'number' ? event.pointerId : 1;
            if (Number.isFinite(event.clientX) && Number.isFinite(event.clientY)) {
                h.ctClientX = event.clientX;
                h.ctClientY = event.clientY;
            }
            if (h.ctCapturedPointers.delete(pid)) {
                h.ctSuppressHostClickUntil = performance.now() + 500;
                if (event.target !== canvas) {
                    event.preventDefault();
                    event.stopPropagation();
                    forwardPointerToCanvas(h, event.type, event);
                }
                if (event.pointerType === 'touch') {
                    h.ctClientX = NaN;
                    h.ctClientY = NaN;
                }
                updateClickThrough(h, false);
                return;
            }
            if (event.pointerType === 'touch' && event.target === canvas) {
                h.ctClientX = NaN;
                h.ctClientY = NaN;
            }
        };
        listen(window, 'pointerup', onClickThroughPointerEnd, { capture: true });
        listen(window, 'pointercancel', onClickThroughPointerEnd, { capture: true });
        const touchId = touch => (typeof touch?.identifier === 'number' ? touch.identifier : 0);
        const hasTrackedTouch = event => {
            if (h.ctCapturedTouches.size === 0) return false;
            for (const list of [event.changedTouches, event.touches]) {
                if (!list) continue;
                for (let i = 0; i < list.length; i++) {
                    if (h.ctCapturedTouches.has(touchId(list[i]))) return true;
                }
            }
            return false;
        };
        listen(window, 'touchstart', event => {
            if (h.forwarding || h.disposed || ownsTarget(event.target) || isMenuTarget(h, event.target)) return;
            const touches = event.changedTouches;
            if (!touches || touches.length === 0) return;
            let hit = clickThroughMustCapture(h);
            if (!hit) {
                for (let i = 0; i < touches.length; i++) {
                    if (clickThroughPointHits(h, touches[i].clientX, touches[i].clientY)) {
                        hit = true;
                        break;
                    }
                }
            }
            if (!hit) return;
            for (let i = 0; i < touches.length; i++) h.ctCapturedTouches.add(touchId(touches[i]));
            if (event.cancelable !== false) event.preventDefault();
        }, { capture: true, passive: false });
        listen(window, 'touchmove', event => {
            if (h.forwarding || h.disposed || !hasTrackedTouch(event)) return;
            if (event.cancelable !== false) event.preventDefault();
        }, { capture: true, passive: false });
        const onClickThroughTouchEnd = event => {
            if (h.disposed || h.ctCapturedTouches.size === 0) return;
            const touches = event.changedTouches;
            if (touches && touches.length > 0) {
                for (let i = 0; i < touches.length; i++) h.ctCapturedTouches.delete(touchId(touches[i]));
                if (event.touches && event.touches.length === 0) h.ctCapturedTouches.clear();
            } else if (!event.touches || event.touches.length === 0) {
                h.ctCapturedTouches.clear();
            }
        };
        listen(window, 'touchend', onClickThroughTouchEnd, { capture: true, passive: true });
        listen(window, 'touchcancel', onClickThroughTouchEnd, { capture: true, passive: true });
        const suppressHostClick = event => {
            if (h.forwarding || h.disposed || ownsTarget(event.target) || isMenuTarget(h, event.target)) return;
            if (h.ctCapturedPointers.size > 0 || (h.ctSuppressHostClickUntil && performance.now() <= h.ctSuppressHostClickUntil)) {
                event.preventDefault();
                event.stopPropagation();
                if (h.ctCapturedPointers.size === 0 && (event.type === 'click' || event.type === 'auxclick' || event.type === 'contextmenu')) {
                    h.ctSuppressHostClickUntil = 0;
                }
            }
        };
        for (const ev of ['mousedown', 'mouseup', 'click', 'auxclick', 'contextmenu']) {
            listen(window, ev, suppressHostClick, { capture: true });
        }
        listen(window, 'wheel', event => {
            if (h.forwarding || h.disposed) return;
            if (Number.isFinite(event.clientX) && Number.isFinite(event.clientY)) {
                h.ctClientX = event.clientX;
                h.ctClientY = event.clientY;
            }
            if (ownsTarget(event.target) || isMenuTarget(h, event.target)) return;
            if (!clickThroughPointHits(h, event.clientX, event.clientY)) {
                updateClickThrough(h, false);
                return;
            }
            setClickThroughIntercept(h, true, false, false);
            const box = canvas.getBoundingClientRect();
            const hx = event.clientX - box.left;
            const hy = event.clientY - box.top;
            if (sendFast) sendFast(FAST_HOVER, 0, hx, hy);
            else send({ kind: 'hover', x: hx, y: hy });
            forwardWheelToCanvas(h, event, box);
            if (event.defaultPrevented) event.stopPropagation?.();
        }, { capture: true, passive: false });
        listen(window, 'pointerout', event => {
            if (h.forwarding || h.disposed || event.relatedTarget != null) return;
            h.ctClientX = NaN;
            h.ctClientY = NaN;
            updateClickThrough(h, false);
        }, { passive: true });
        listen(window, 'scroll', () => updateClickThrough(h, false), { capture: true, passive: true });
        listen(window, 'resize', () => updateClickThrough(h, false), { passive: true });
        const onDragTrack = event => {
            if (h.disposed || !Number.isFinite(event.clientX) || !Number.isFinite(event.clientY)) return;
            h.ctClientX = event.clientX;
            h.ctClientY = event.clientY;
            updateClickThrough(h, false);
        };
        listen(window, 'dragenter', onDragTrack, { capture: true, passive: true });
        listen(window, 'dragover', onDragTrack, { capture: true, passive: true });
    }
    queueMicrotask(() => {
        if (!h.disposed && !embedded && !page && !h.clickThroughEmpty && !h.preserveHostFocus && document.activeElement === document.body) {
            if (h.key || h.appIme) focusInput(h);
            else canvas.focus({ preventScroll: true });
        }
    });
    return h;
}

// Reapplies the synced non-secure selection after focus moves to the hidden text field (browsers
// collapse an unfocused field's selection to 0), without disturbing an active composition.
function reselect(h) {
    if (!h.selection || h.field === h.password || h.composing) return;
    const field = h.field;
    const [start, end, direction] = h.selection;
    // Collapsed carets report 'none' in Chromium; avoid spurious updateSelection calls.
    const dirMismatch = start !== end && field.selectionDirection !== direction;
    if (field.selectionStart !== start || field.selectionEnd !== end || dirMismatch) {
        const syncing = h.syncing;
        h.syncing = true;
        try { field.setSelectionRange(start, end, direction); }
        catch {}
        finally { h.syncing = syncing; }
    }
}

// Prepares and focuses the active hidden input (`h.textarea`, `h.input`, or `h.password`) when
// `h.key` is set. Sets `inert = false` and the field's `inputMode` BEFORE calling `focus()` so
// iOS Safari evaluates `shouldShowAutomaticKeyboardUI` with the semantic keyboard mode at the
// moment of focus (while keeping `opacity: 0` so WebKit suppresses native selection UI and
// zoom-to-focus per r238146). When `force` is true (called from `activate()` inside a user
// gesture), `focus()` runs even when `field` is already `document.activeElement` so WebKit's
// `Element::focus` invokes `elementDidRefocus` (r188405/r290646) to re-present the keyboard if
// dismissed while staying a zero-flicker no-op when the keyboard is already showing (r242833).
function activeAutoTextbox(h, key = h.key) {
    if (!h.automation || !key) return null;
    const el = h.a11yByPath.get(key);
    return el && el._autoTextbox && !isA11yMasked(h, el) ? el : null;
}

function isFieldFocused(h) {
    return activeElementIn(h) === (activeAutoTextbox(h) ?? h.field);
}

function parkHiddenFields(h) {
    for (const f of [h.textarea, h.input, h.password]) {
        f.inert = true;
        f.removeAttribute('aria-hidden');
        f.removeAttribute(h.testIdAttr);
        f.removeAttribute('enterkeyhint');
        f.value = '';
    }
}

function focusInput(h, force = false) {
    const mirrorField = activeAutoTextbox(h);
    if (mirrorField) {
        h.focusGen += 1;
        h.pendingFieldBlur = false;
        h.cancelReconcile?.();
        parkHiddenFields(h);
        if (force || activeElementIn(h) !== mirrorField) mirrorField.focus({ preventScroll: true });
        if (activeElementIn(h) === mirrorField) h.domFocused = true;
        return;
    }
    const field = h.field;
    h.focusGen += 1;
    h.pendingFieldBlur = false;
    h.cancelReconcile?.();
    if (field.inert) field.inert = false;
    removeAttrIfPresent(field, 'aria-hidden');
    const nextMode = h.inputMode || 'text';
    if (field.inputMode !== nextMode) field.inputMode = nextMode;
    const prevFocusing = h.focusingField;
    h.focusingField = true;
    try {
        if (force || activeElementIn(h) !== field) field.focus({ preventScroll: true });
        if (activeElementIn(h) === field) {
            h.domFocused = true;
            if (!h.key && h.appIme && field === h.textarea) h.setAppImeEnabled?.(true);
        }
        reselect(h);
    } finally {
        h.focusingField = prevFocusing;
    }
}

export function sync(
    h, key, text, base, anchor, focus, secure,
    singleLine = false, inputMode = 'text', autofill = '',
    peerKey = '', peerSecure = false, peerAutofill = '', peerType = '', testId = '',
    appIme = false, enterKeyHint = '', autocapitalize = '', autocorrect = '',
    clamped = false,
) {
    const wantAppIme = !key && !!appIme;
    if (h.composing && ((key && key === h.key) || (wantAppIme && h.appIme))) return;
    const prevSyncGen = h.syncGen;
    const wasComposing = h.composing;
    h.syncGen += 1;
    const needsDomReset = !!h.imeNeedsDomReset;
    h.imeNeedsDomReset = false;
    h.composing = false;
    h.composition = '';
    h.compositionPending = false;
    h.compositionJustEnded = false;
    h.compositionGen += 1;
    clearPreeditState(h);
    h.appImePending = false;
    h.appImePreedit = null;
    h.appImeJustEnded = false;
    h.syncing = true;
    const active = activeElementIn(h);
    const editing = active === h.textarea || active === h.input || active === h.password || !!(active?._autoTextbox && h.a11y.contains(active));
    const { dom, crlfs } = key && !secure ? normalizeTextarea(text) : { dom: '', crlfs: null };
    const mode = wantAppIme ? 'text' : (inputMode || 'text');
    const af = wantAppIme ? '' : (autofill || '');
    const hint = wantAppIme ? '' : (enterKeyHint || '');
    const autoCap = wantAppIme ? '' : (autocapitalize || '');
    const autoCorr = wantAppIme ? '' : (autocorrect || '');
    const useInput = !secure && !wantAppIme && !!singleLine && (mode !== 'text' || af !== '');
    const nextField = secure ? h.password : (useInput ? h.input : h.textarea);
    if (!key || key !== h.key || nextField !== h.field) {
        h.field._a11yOwnerKey = '';
    }
    if (key !== h.key || nextField !== h.field) {
        h.focusSemSig = '';
    }
    let nextSelection = null;
    if (key && !wantAppIme && !secure) {
        const domAnchor = rawToDom(anchor, crlfs), domFocus = rawToDom(focus, crlfs);
        const start = Math.min(domAnchor, domFocus), end = Math.max(domAnchor, domFocus);
        const direction = domAnchor > domFocus ? 'backward' : 'forward';
        nextSelection = [start, end, direction];
    }
    const selChanged = !!(nextSelection && h.selection && (
        h.selection[0] !== nextSelection[0]
        || h.selection[1] !== nextSelection[1]
        || (nextSelection[0] !== nextSelection[1] && h.selection[2] !== nextSelection[2])
    ));
    const sameSnapshot = !!key && !wantAppIme && !secure
        && key === h.key && nextField === h.field
        && text === h.value && base === h.base
        && mode === h.inputMode && af === h.autofill;
    if (!sameSnapshot || selChanged) {
        h.imeSoftReset = false;
    }
    if (!needsDomReset && !wasComposing && sameSnapshot
        && h.imeHardResetGen !== 0 && h.imeHardResetGen === prevSyncGen) {
        h.imeHardResetGen = h.syncGen;
    } else {
        clearImeHardReset(h);
    }
    h.key = key; h.appIme = wantAppIme; h.base = base; h.value = text; h.domValue = dom; h.crlfs = crlfs; h.clamped = !!(key && !secure && !wantAppIme && clamped);
    h.inputMode = mode; h.enterKeyHint = hint; h.autofill = af; h.autocapitalize = autoCap; h.autocorrect = autoCorr;
    h.peerKey = key ? (peerKey || '') : '';
    h.peerSecure = key ? !!peerSecure : false;
    if (h.password.value !== '') h.password.value = '';
    h.field = nextField;
    if (!key && !wantAppIme) {
        h.focusGen += 1;
        h.pendingFieldBlur = false;
        h.domFocused = false;
        h.cancelReconcile?.();
        h.setAppImeEnabled?.(false);
        h.selection = null;
        h.textarea.value = '';
        h.input.value = '';
        if (editing) {
            if (h.preserveHostFocus && h.tabExiting) {
                handOffCanvasTabExit(h, active);
            } else if (h.preserveHostFocus && !h.runeFocused) {
                releaseHostFocus(h, active);
            } else {
                h.canvas.focus({ preventScroll: true });
                if (activeElementIn(h) === active) active.blur?.();
            }
        }
        const idleMode = coarse() ? 'none' : 'text';
        for (const f of [h.textarea, h.input, h.password]) {
            if (!f.inert) f.inert = true;
            removeAttrIfPresent(f, 'aria-hidden');
            removeAttrIfPresent(f, h.testIdAttr);
            removeAttrIfPresent(f, 'enterkeyhint');
            if (f.inputMode !== idleMode) f.inputMode = idleMode;
        }
    } else if (wantAppIme) {
        h.selection = null;
        if (h.textarea.inert) h.textarea.inert = false;
        removeAttrIfPresent(h.textarea, 'aria-hidden');
        removeAttrIfPresent(h.textarea, h.testIdAttr);
        if (h.textarea.inputMode !== 'text') h.textarea.inputMode = 'text';
        setAttrIfChanged(h.textarea, 'autocapitalize', 'off');
        setAttrIfChanged(h.textarea, 'autocorrect', 'off');
        if (h.textarea.autocomplete !== 'off') h.textarea.autocomplete = 'off';
        setAttrIfChanged(h.textarea, 'autocomplete', 'off');
        if (h.textarea.spellcheck !== false) h.textarea.spellcheck = false;
        removeAttrIfPresent(h.textarea, 'enterkeyhint');
        if (h.textarea.value !== '') h.textarea.value = '';
        h.input.value = '';
        for (const f of [h.input, h.password]) {
            f.inert = true;
            f.removeAttribute('aria-hidden');
            if (f.getAttribute(h.testIdAttr) !== null) f.removeAttribute(h.testIdAttr);
            if (f.getAttribute('enterkeyhint') !== null) f.removeAttribute('enterkeyhint');
        }
        if (editing && active !== h.textarea) activate(h);
        else if (active === h.canvas && !h.pendingFieldBlur) focusInput(h);
        else if (active === h.textarea) {
            h.focusGen += 1;
            h.pendingFieldBlur = false;
            h.cancelReconcile?.();
            h.domFocused = true;
            h.setAppImeEnabled?.(true);
        }
    } else if (activeAutoTextbox(h, key)) {
        h.setAppImeEnabled?.(false);
        const mirrorField = activeAutoTextbox(h, key);
        parkHiddenFields(h);
        applyInputSemantics(mirrorField, mode, af, secure, hint, autoCap, autoCorr);
        h.selection = null;
        if ((editing && active !== mirrorField) || (active === h.canvas && !h.pendingFieldBlur)) {
            mirrorField.focus({ preventScroll: true });
        }
        if (activeElementIn(h) === mirrorField) h.domFocused = true;
    } else {
        h.setAppImeEnabled?.(false);
        if (h.field.inert) h.field.inert = false;
        removeAttrIfPresent(h.field, 'aria-hidden');
        if (testId) {
            if (h.field.getAttribute(h.testIdAttr) !== testId) h.field.setAttribute(h.testIdAttr, testId);
        } else if (h.field.getAttribute(h.testIdAttr) !== null) {
            h.field.removeAttribute(h.testIdAttr);
        }
        applyInputSemantics(h.field, mode, af, secure, hint, autoCap, autoCorr);
        h.inputMode = h.field.inputMode;
        const hardResetDom = needsDomReset && !h.imeSoftReset;
        if (h.field === h.textarea || h.field === h.input) {
            const other = h.field === h.textarea ? h.input : h.textarea;
            if (h.field.value !== dom) {
                if (hardResetDom) armImeHardReset(h);
                h.field.value = dom;
            } else if (hardResetDom && dom.length > 0) {
                // Force Blink's InputMethodController::Clear() without blurring when the
                // committed DOM value already matches the synced snapshot.
                armImeHardReset(h);
                h.field.value = '';
                h.field.value = dom;
            }
            if (other.value !== '') other.value = '';
        } else {
            if (h.textarea.value !== '') h.textarea.value = '';
            if (h.input.value !== '') h.input.value = '';
        }
        h.selection = nextSelection;
        if (editing && active !== h.field) activate(h);
        else if (active === h.canvas && !h.pendingFieldBlur) focusInput(h);
        else {
            if (h.field.inputMode !== h.inputMode) h.field.inputMode = h.inputMode;
            if (active === h.field) h.domFocused = true;
            reselect(h);
        }
        // Pair the sibling credential input inside `h.form` when present so password managers
        // detect the login form and can fill both fields simultaneously; mark all other inactive
        // fields inert so they stay out of focus and assistive trees.
        const peerField = h.peerKey ? (h.peerSecure ? h.password : h.input) : null;
        for (const f of [h.textarea, h.input, h.password]) {
            if (f === h.field) continue;
            if (f.getAttribute(h.testIdAttr) !== null) f.removeAttribute(h.testIdAttr);
            if (f.getAttribute('enterkeyhint') !== null) f.removeAttribute('enterkeyhint');
            if (f === peerField) {
                if (f.inert) f.inert = false;
                setAttrIfChanged(f, 'aria-hidden', 'true');
                if (h.peerSecure) {
                    const pAf = peerAutofill || 'current-password';
                    if (f.autocomplete !== pAf) f.autocomplete = pAf;
                    setAttrIfChanged(f, 'autocomplete', pAf);
                    const pName = pAf === 'new-password' ? 'new-password' : 'password';
                    if (f.name !== pName) f.name = pName;
                    setAttrIfChanged(f, 'name', pName);
                } else {
                    const pType = peerType === 'email' ? 'email' : 'text';
                    if (f.type !== pType) f.type = pType;
                    const pAf = peerAutofill || 'username';
                    if (f.autocomplete !== pAf) f.autocomplete = pAf;
                    setAttrIfChanged(f, 'autocomplete', pAf);
                    const pName = pAf === 'email' ? 'email' : 'username';
                    if (f.name !== pName) f.name = pName;
                    setAttrIfChanged(f, 'name', pName);
                }
                if (f.value !== '') f.value = '';
            } else {
                if (!f.inert) f.inert = true;
                removeAttrIfPresent(f, 'aria-hidden');
            }
        }
    }
    h.syncing = false;
    applyKeyboardShift(h);
}

// Drops browser composition tracking after Rune finished/cancelled composition (e.g. on blur or hide).
export function cancelIme(h) {
    const wasComposingField = !!(h.composing && h.key);
    h.imeSoftReset = wasComposingField && h.preeditDomValue === null;
    h.imeNeedsDomReset = wasComposingField;
    h.composing = false;
    h.composition = '';
    h.compositionPending = false;
    h.compositionJustEnded = false;
    h.compositionGen += 1;
    clearPreeditState(h);
    h.appImePending = false;
    h.appImePreedit = null;
    h.appImeJustEnded = false;
    if (h.appIme && !h.key) h.textarea.value = '';
}

export function syncCopy(h, text) {
    h.copyText = text;
}

export function syncFieldCopy(h, text) {
    if (!h.disposed) h.fieldCopyText = String(text ?? '');
}

// What the right-click Rune just heard is on: 'app' (an element's menu, which Rune draws),
// 'app_field' (an app-owned menu on a text field, which Shift+right-click overrides to 'field'),
// 'primary' (macOS Ctrl+click kept primary by `El::control_click_presses`), 'field', 'text' or ''
// (`RuntimeCore::secondary_claim_web`).
export function syncSecondary(h, claim) {
    h.secondary = claim;
}

// Whether the app opted into hardware media transport keys (`App::media_keys`).
export function syncMediaKeys(h, enabled) {
    h.mediaKeys = !!enabled;
}

function clearMiddlePasteSuppression(h) {
    if (h.middlePasteTimer) {
        clearTimeout(h.middlePasteTimer);
        h.middlePasteTimer = 0;
    }
    h.suppressMiddlePaste = false;
}

function armMiddlePasteSuppression(h) {
    h.suppressMiddlePaste = true;
    if (h.middlePasteTimer) clearTimeout(h.middlePasteTimer);
    h.middlePasteTimer = setTimeout(() => {
        h.middlePasteTimer = 0;
        h.suppressMiddlePaste = false;
    }, 0);
}

function resetAutoscrollState(h) {
    h.autoscroll = false;
    h.middleDownInAutoscroll = false;
    h.autoscrollSwallowPointerId = null;
    clearMiddlePasteSuppression(h);
}

// Tracks whether Rune's middle-click autoscroll is currently active (held or latched) so the
// bridge suppresses Linux primary-selection paste into the hidden IME field, keeps mirror links
// disarmed while panning, and forwards clicks/keys that dismiss autoscroll cleanly.
export function syncAutoscroll(h, active) {
    const next = !!active;
    if (h.autoscroll === next) return;
    h.autoscroll = next;
    if (next) {
        clearMiddlePasteSuppression(h);
        disarmLink(h);
        disarmMenu(h);
    } else {
        armMiddlePasteSuppression(h);
    }
    if (h.clickThroughEmpty) updateClickThrough(h, false);
}

function ownsBridgeTarget(h, target) {
    return target === h.canvas || target === h.textarea || target === h.input || target === h.password || target === h.form
        || (typeof Node === 'function' && target instanceof Node && (
            !!h.a11y?.contains?.(target)
            || !!h.focusContainer?.contains?.(target)
            || !!h.touchHandles?.root?.contains?.(target)
        ))
        || target === h.nativeViewsShield
        || isNativeViewTarget(h, target);
}

function isMenuTarget(h, target) {
    if (typeof h.menu?.done !== 'function' || !Array.isArray(h.menu.menus)) return false;
    return h.menu.menus.some(m => m.menu === target || (typeof Node === 'function' && target instanceof Node && m.menu.contains?.(target)));
}

export function ownsFocusTarget(h, target) {
    if (!h || h.disposed || !target) return false;
    return ownsBridgeTarget(h, target)
        || isMenuTarget(h, target)
        || !!target.hasAttribute?.('data-rune-clipboard');
}

function blurTarget(h, event, leaving) {
    if (event?.relatedTarget != null) return event.relatedTarget;
    const active = activeElementIn(h);
    return active && active !== leaving ? active : null;
}

function isHostFocusable(h, el) {
    const document = handleDoc(h);
    if (!el || el === document.body || el === document.documentElement) return false;
    if (ownsBridgeTarget(h, el) || isMenuTarget(h, el)) return false;
    if (el.hasAttribute?.('data-rune-clipboard')) return false;
    if (el.isConnected === false || el.disabled || el.inert) return false;
    return typeof el.focus === 'function';
}

function rawTarget(event) {
    if (typeof event?.composedPath === 'function') {
        const path = event.composedPath();
        if (Array.isArray(path) && path.length > 0 && path[0]) return path[0];
    }
    return event?.target ?? null;
}

function activeElementIn(h) {
    const document = handleDoc(h);
    const root = typeof h?.canvas?.getRootNode === 'function' ? h.canvas.getRootNode() : null;
    let cur = (root && root !== document && 'activeElement' in root && root.activeElement)
        ? root.activeElement
        : (typeof document !== 'undefined' ? (document.activeElement ?? null) : null);
    while (cur && cur.shadowRoot && cur.shadowRoot.activeElement) {
        cur = cur.shadowRoot.activeElement;
    }
    return cur;
}

function restoreBridgeSubtreesAfterTabExit(h) {
    if (h.tabExitRestoreTimer) {
        clearTimeout(h.tabExitRestoreTimer);
        h.tabExitRestoreTimer = 0;
    }
    const saved = h.tabExitSavedInert;
    h.tabExitSavedInert = null;
    if (!saved) return;
    if (h.a11y) h.a11y.inert = saved.a11y;
    if (h.focusContainer && saved.focusContainer !== undefined) h.focusContainer.inert = saved.focusContainer;
    if (h.nativeViews && saved.nativeViews !== undefined) h.nativeViews.inert = saved.nativeViews;
    if (h.nativeViewsUnder && saved.nativeViewsUnder !== undefined) h.nativeViewsUnder.inert = saved.nativeViewsUnder;
}

function suspendBridgeSubtreesForTabExit(h) {
    if (!h.preserveHostFocus || h.disposed) return;
    if (!h.tabExitSavedInert) {
        h.tabExitSavedInert = {
            a11y: h.a11y ? !!h.a11y.inert : false,
            focusContainer: h.focusContainer ? !!h.focusContainer.inert : undefined,
            nativeViews: h.nativeViews ? !!h.nativeViews.inert : undefined,
            nativeViewsUnder: h.nativeViewsUnder ? !!h.nativeViewsUnder.inert : undefined,
        };
    } else {
        if (h.focusContainer && h.tabExitSavedInert.focusContainer === undefined) {
            h.tabExitSavedInert.focusContainer = !!h.focusContainer.inert;
        }
        if (h.nativeViews && h.tabExitSavedInert.nativeViews === undefined) {
            h.tabExitSavedInert.nativeViews = !!h.nativeViews.inert;
        }
        if (h.nativeViewsUnder && h.tabExitSavedInert.nativeViewsUnder === undefined) {
            h.tabExitSavedInert.nativeViewsUnder = !!h.nativeViewsUnder.inert;
        }
    }
    if (h.a11y) h.a11y.inert = true;
    if (h.focusContainer) h.focusContainer.inert = true;
    if (h.nativeViews) h.nativeViews.inert = true;
    if (h.nativeViewsUnder) h.nativeViewsUnder.inert = true;
    if (h.tabExitRestoreTimer) clearTimeout(h.tabExitRestoreTimer);
    h.tabExitRestoreTimer = setTimeout(() => restoreBridgeSubtreesAfterTabExit(h), 0);
}

function handOffCanvasTabExit(h, active = activeElementIn(h)) {
    h.priorHostFocus = null;
    const prevSuppress = h.suppressTabEnter;
    h.suppressTabEnter = true;
    try {
        h.canvas.focus({ preventScroll: true });
    } catch {} finally {
        h.suppressTabEnter = prevSuppress;
    }
    if (active && active !== h.canvas && activeElementIn(h) === active) {
        try { active.blur?.(); } catch {}
    }
    suspendBridgeSubtreesForTabExit(h);
}

function rememberHostFocus(h, candidate = activeElementIn(h)) {
    if (!h.preserveHostFocus || h.disposed) return;
    if (isHostFocusable(h, candidate)) h.priorHostFocus = candidate;
}

function releaseHostFocus(h, active = activeElementIn(h)) {
    if (!h.preserveHostFocus || h.disposed) return false;
    const prev = h.priorHostFocus;
    h.priorHostFocus = null;
    if (isHostFocusable(h, prev)) {
        try { prev.focus({ preventScroll: true }); } catch {}
        if (activeElementIn(h) === prev) return true;
    }
    if (active && typeof active.blur === 'function' && activeElementIn(h) === active) {
        try { active.blur(); } catch {}
    }
    return true;
}

// Syncs whether Rune holds logical focus on any control or text/IME proxy under
// `App::preserve_host_focus(true)`. When focus leaves Rune while the canvas holds DOM focus,
// cleanly releases DOM focus back to the host page unless a boundary Tab exit is handing off
// natively to the browser.
export function syncRuneFocus(h, focused) {
    if (h.disposed || !h.preserveHostFocus) return;
    const next = !!focused;
    const was = h.runeFocused;
    h.runeFocused = next;
    if (h.tabExiting && !next) {
        h.priorHostFocus = null;
        if (h.inhibitShortcutsWanted) reconcileKeyboardLock(h);
        return;
    }
    if (was && !next && !h.key && !h.appIme && typeof h.menu?.done !== 'function' && activeElementIn(h) === h.canvas) {
        releaseHostFocus(h, h.canvas);
    }
    if (h.inhibitShortcutsWanted) reconcileKeyboardLock(h);
}

function clickThroughPointHits(h, clientX, clientY) {
    if (!Number.isFinite(clientX) || !Number.isFinite(clientY)) return false;
    const rects = h.ctRects;
    if (!rects || rects.length < 4) return false;
    const box = h.canvas.getBoundingClientRect();
    if (!(box.width > 0 && box.height > 0)) return false;
    const x = clientX - box.left;
    const y = clientY - box.top;
    if (x < 0 || y < 0 || x >= box.width || y >= box.height) return false;
    for (let i = 0; i + 3 < rects.length; i += 4) {
        if (x >= rects[i] && y >= rects[i + 1] && x < rects[i + 2] && y < rects[i + 3]) {
            return true;
        }
    }
    return false;
}

function clickThroughMustCapture(h) {
    return !!(h.ctCapture
        || h.pressedPointers.size > 0
        || h.ctCapturedPointers.size > 0
        || h.activeTouchId !== null
        || h.a11yTouchId !== null
        || h.pointerLocked
        || h.autoscroll
        || typeof h.menu?.done === 'function'
        || h.fieldArmed
        || h.armed);
}

function setClickThroughIntercept(h, intercept, flush = false, deferLeave = false) {
    if (!h.clickThroughEmpty || h.disposed) return false;
    const next = !!intercept;
    if (h.ctIntercepting === next) return false;
    h.ctIntercepting = next;
    if (h.nvShieldActive) syncCanvasAndShieldPointerEvents(h);
    else if (h.canvas.style) h.canvas.style.pointerEvents = next ? 'auto' : 'none';
    if (flush && next) flushLayout(h.nvShieldActive && h.nativeViewsShield ? h.nativeViewsShield : h.canvas);
    if (!next) {
        disarmLink(h);
        if (deferLeave) {
            queueMicrotask(() => {
                if (!h.disposed && h.clickThroughEmpty && !h.ctIntercepting && !clickThroughMustCapture(h)) {
                    h.send({ kind: 'leave' });
                }
            });
        }
    }
    return true;
}

function updateClickThrough(h, deferLeave = false) {
    if (!h.clickThroughEmpty || h.disposed) return false;
    const intercept = clickThroughMustCapture(h) || clickThroughPointHits(h, h.ctClientX, h.ctClientY);
    return setClickThroughIntercept(h, intercept, false, deferLeave);
}

// Updates the active capture flag and canvas-local CSS-point hit rects (`[x0, y0, x1, y1, ...]`)
// for `App::click_through_empty(true)`, immediately syncing `canvas.style.pointerEvents`.
export function syncClickThrough(h, capture, rects) {
    if (!h || h.disposed || !h.clickThroughEmpty) return;
    h.ctCapture = !!capture;
    h.ctRects = rects && rects.length >= 4 ? Float32Array.from(rects) : null;
    updateClickThrough(h, true);
}

function releaseWakeLockSentinel(sentinel) {
    try {
        const p = sentinel?.release?.();
        if (p && typeof p.catch === 'function') p.catch(() => {});
    } catch {}
}

function requestWakeLock(h) {
    const document = handleDoc(h);
    if (h.disposed || !h.keepAwakeWanted) return;
    if (h.wakeLockSentinel && !h.wakeLockSentinel.released) return;
    if (h.wakeLockPending) return;
    if (typeof document !== 'undefined' && document.visibilityState === 'hidden') return;
    const wakeLock = globalThis.navigator?.wakeLock;
    if (!wakeLock || typeof wakeLock.request !== 'function') return;
    const gen = ++h.wakeLockGen;
    h.wakeLockPending = true;
    let req;
    try {
        req = Promise.resolve(wakeLock.request('screen'));
    } catch {
        h.wakeLockPending = false;
        return;
    }
    req.then(sentinel => {
            if (h.wakeLockGen !== gen || h.disposed || !h.keepAwakeWanted) {
                releaseWakeLockSentinel(sentinel);
                return;
            }
            h.wakeLockPending = false;
            h.wakeLockSentinel = sentinel;
            if (typeof sentinel?.addEventListener === 'function') {
                sentinel.addEventListener('release', () => {
                    if (h.wakeLockSentinel === sentinel) {
                        h.wakeLockSentinel = null;
                    }
                }, { once: true });
            }
        })
        .catch(() => {
            if (h.wakeLockGen === gen) {
                h.wakeLockPending = false;
            }
        });
}

// Requests or releases a Screen Wake Lock (`navigator.wakeLock.request("screen")`) for
// `App::keep_awake` / `Tx::set_keep_awake`. Fails soft when unsupported or denied, and
// re-acquires automatically when the document becomes visible again.
export function syncKeepAwake(h, enabled) {
    const want = !!enabled && !h.disposed;
    h.keepAwakeWanted = want;
    if (!want) {
        h.wakeLockGen++;
        h.wakeLockPending = false;
        const sentinel = h.wakeLockSentinel;
        h.wakeLockSentinel = null;
        if (sentinel) releaseWakeLockSentinel(sentinel);
        return;
    }
    requestWakeLock(h);
}

let keyboardLockOwner = null;
let keyboardLockEpoch = 0;

function isHandleKeyboardFocused(h) {
    const document = handleDoc(h);
    if (typeof document?.hasFocus === 'function' && !document.hasFocus()) return false;
    if (!h.embedded && !h.page) return true;
    const active = activeElementIn(h);
    if (!active) return false;
    return active === h.canvas
        || active === h.textarea
        || active === h.input
        || active === h.password
        || !!h.a11y?.contains?.(active)
        || !!h.focusContainer?.contains?.(active);
}

function reportShortcutsInhibitStatus(h, status) {
    if (h.shortcutsInhibitStatus === status) return;
    h.shortcutsInhibitStatus = status;
    if (!h.disposed && typeof h.send === 'function') {
        h.send({ kind: 'shortcuts_inhibit', status });
    }
}

function releaseKeyboardLock(h, reportStatus = 'inactive') {
    h.shortcutsLockGen++;
    h.shortcutsLockPending = false;
    if (h.shortcutsLocked) {
        h.shortcutsLocked = false;
        if (keyboardLockOwner === h) {
            keyboardLockOwner = null;
            keyboardLockEpoch++;
            try { globalThis.navigator?.keyboard?.unlock?.(); } catch {}
        }
    } else if (keyboardLockOwner === h) {
        keyboardLockOwner = null;
        keyboardLockEpoch++;
    }
    reportShortcutsInhibitStatus(h, reportStatus);
}

function reconcileKeyboardLock(h) {
    const document = handleDoc(h);
    if (h.disposed || !h.inhibitShortcutsWanted) {
        releaseKeyboardLock(h, 'inactive');
        return;
    }
    const kb = globalThis.navigator?.keyboard;
    if (!kb || typeof kb.lock !== 'function') {
        releaseKeyboardLock(h, 'unsupported');
        return;
    }
    const visible = typeof document.visibilityState === 'string' ? document.visibilityState === 'visible' : !document.hidden;
    if (!isHandleKeyboardFocused(h) || !visible || !isHandleFullScreen(h)) {
        releaseKeyboardLock(h, 'inactive');
        return;
    }
    if (h.shortcutsLocked || h.shortcutsLockPending) return;
    const gen = ++h.shortcutsLockGen;
    const epoch = ++keyboardLockEpoch;
    keyboardLockOwner = h;
    h.shortcutsLockPending = true;
    let req;
    try {
        req = Promise.resolve(kb.lock());
    } catch {
        h.shortcutsLockPending = false;
        if (keyboardLockOwner === h && keyboardLockEpoch === epoch) keyboardLockOwner = null;
        reportShortcutsInhibitStatus(h, 'inactive');
        return;
    }
    req.then(
        () => {
            const stillVisible = typeof document.visibilityState === 'string' ? document.visibilityState === 'visible' : !document.hidden;
            const isCurrentOwner = keyboardLockOwner === h && keyboardLockEpoch === epoch;
            const newerOwnerActive = keyboardLockOwner !== null && !isCurrentOwner;
            if (h.shortcutsLockGen !== gen || h.disposed || !h.inhibitShortcutsWanted || !isHandleKeyboardFocused(h) || !stillVisible || !isHandleFullScreen(h) || !isCurrentOwner) {
                if (!newerOwnerActive) {
                    keyboardLockOwner = null;
                    keyboardLockEpoch++;
                    try { globalThis.navigator?.keyboard?.unlock?.(); } catch {}
                }
                if (h.shortcutsLockGen === gen) {
                    h.shortcutsLockPending = false;
                    h.shortcutsLocked = false;
                    reportShortcutsInhibitStatus(h, 'inactive');
                }
                return;
            }
            h.shortcutsLockPending = false;
            h.shortcutsLocked = true;
            reportShortcutsInhibitStatus(h, 'active');
        },
        () => {
            if (keyboardLockOwner === h && keyboardLockEpoch === epoch) keyboardLockOwner = null;
            if (h.shortcutsLockGen === gen) {
                h.shortcutsLockPending = false;
                h.shortcutsLocked = false;
                reportShortcutsInhibitStatus(h, 'inactive');
            }
        },
    );
}

// Requests or releases the Keyboard Lock API (`navigator.keyboard.lock()`) while this handle is
// focused and in fullscreen, releasing immediately on blur, fullscreen exit, hide, disable, or destroy.
export function syncInhibitShortcuts(h, enabled) {
    const want = !!enabled && !h.disposed;
    h.inhibitShortcutsWanted = want;
    if (!want) {
        releaseKeyboardLock(h, 'inactive');
        return;
    }
    reconcileKeyboardLock(h);
}

// Upgrades an already-active plain pointer lock to `{ unadjustedMovement: true }` in place
// (W3C Pointer Lock 2.0 step 6.3). If unsupported, the original plain lock remains intact and
// the fallback is cached so later locks skip the upgrade.
function upgradeUnadjustedMovement(h, seq) {
    const document = handleDoc(h);
    if (h.disposed || h.pointerLockUnadjustedFailed || !h.pointerLocked || h.pointerLockSeq !== seq) return;
    const canvas = h.canvas;
    if (document.pointerLockElement !== canvas || typeof canvas.requestPointerLock !== 'function') return;
    try {
        const res = canvas.requestPointerLock({ unadjustedMovement: true });
        if (res && typeof res.then === 'function') {
            res.then(
                () => {},
                err => {
                    if (err && err.name === 'NotSupportedError') {
                        h.pointerLockUnadjustedFailed = true;
                    }
                },
            );
        } else {
            h.pointerLockUnadjustedFailed = true;
        }
    } catch (err) {
        if (err && (err.name === 'NotSupportedError' || err.name === 'TypeError')) {
            h.pointerLockUnadjustedFailed = true;
        }
    }
}

// Requests plain pointer lock synchronously inside the user gesture so the first click never
// depends on an asynchronous retry (which can lose transient activation or race a stale
// `pointerlockerror` when a platform rejects `unadjustedMovement`). Once `pointerlockchange`
// confirms the lock, `upgradeUnadjustedMovement` upgrades it in place where supported. Any
// refusal (`SecurityError`, missing API, or `pointerlockerror`) reports
// `{ kind: 'pointer_lock', locked: false, refused: true }` so Rune returns cleanly to Ready.
export function requestPointerLock(h) {
    if (h.disposed) return;
    const canvas = h.canvas;
    if (typeof canvas.requestPointerLock !== 'function') {
        h.syncing = true;
        try { h.send({ kind: 'pointer_lock', locked: false, refused: true }); }
        finally { h.syncing = false; }
        return;
    }
    const seq = ++h.pointerLockSeq;
    h.pointerLockPending = true;
    h.pointerLockHasPromise = false;
    const fail = () => {
        if (h.disposed || h.pointerLockSeq !== seq) return;
        h.pointerLockPending = false;
        h.pointerLockHasPromise = false;
        h.send({ kind: 'pointer_lock', locked: false, refused: true });
    };
    h.syncing = true;
    try {
        h.pointerLockCalling = true;
        h.pointerLockSyncError = false;
        let res;
        try {
            res = canvas.requestPointerLock();
        } finally {
            h.pointerLockCalling = false;
        }
        if (res && typeof res.then === 'function') {
            // Keep `pointerLockHasPromise` true until `pointerlockchange` or `fail`, never
            // clearing it in a fulfillment microtask before `pointerlockchange` fires.
            h.pointerLockHasPromise = true;
            h.pointerLockSyncError = false;
            res.then(() => {}, fail);
        } else if (h.pointerLockSyncError) {
            h.pointerLockSyncError = false;
            fail();
        }
    } catch {
        fail();
    } finally {
        h.syncing = false;
    }
}

export function exitPointerLock(h) {
    const document = handleDoc(h);
    h.pointerLockSeq++;
    h.pointerLockPending = false;
    h.pointerLockHasPromise = false;
    if (document.pointerLockElement === h.canvas && typeof document.exitPointerLock === 'function') {
        h.syncing = true;
        try { document.exitPointerLock(); }
        catch {}
        finally { h.syncing = false; }
    }
}

function currentFullScreenElement(h) {
    const document = handleDoc(h);
    const shadow = canvasShadowRoot(h?.canvas);
    const shadowFs = shadow?.fullscreenElement ?? shadow?.webkitFullscreenElement ?? null;
    if (shadowFs) return shadowFs;
    if (typeof document === 'undefined' || !document) return null;
    return document.fullscreenElement ?? document.webkitFullscreenElement ?? null;
}

function fullScreenTarget(h) {
    const document = handleDoc(h);
    if (h.embedded) return h.canvas?.parentElement || canvasShadowRoot(h.canvas)?.host || h.canvas || null;
    return (typeof document !== 'undefined' && document?.documentElement) || h.canvas || null;
}

function isHandleFullScreen(h) {
    const document = handleDoc(h);
    const fs = currentFullScreenElement(h);
    if (!fs) return false;
    const target = fullScreenTarget(h);
    return fs === target || fs === h.canvas || (!h.embedded && fs === document.body);
}

// Enters (`active = true`) or exits (`active = false`) browser fullscreen synchronously inside
// the active user gesture. Full-window pages target `document.documentElement` so IME, a11y,
// popup mirrors, and the CPU-first handover canvas stay inside the fullscreen subtree; inline
// `App::canvas_id` embeds target the canvas container (`canvas.parentElement`, falling back to
// `canvas`). Never updates `h.fullScreen` optimistically: state updates strictly from
// `fullscreenchange`. Missing APIs and rejected promises are ignored cleanly.
export function setFullScreen(h, active) {
    const document = handleDoc(h);
    if (!h || h.disposed || !document) return;
    const want = !!active;
    if (want === isHandleFullScreen(h)) return;
    if (want) {
        if (document.fullscreenEnabled === false && !document.webkitFullscreenEnabled) return;
        const target = fullScreenTarget(h);
        const req = target?.requestFullscreen || target?.webkitRequestFullscreen;
        if (typeof req !== 'function') return;
        h.syncing = true;
        try {
            const res = req.call(target);
            if (res && typeof res.then === 'function') res.then(() => {}, () => {});
        } catch {}
        finally { h.syncing = false; }
        return;
    }
    const exit = document.exitFullscreen || document.webkitExitFullscreen;
    if (typeof exit !== 'function') return;
    h.syncing = true;
    try {
        const res = exit.call(document);
        if (res && typeof res.then === 'function') res.then(() => {}, () => {});
    } catch {}
    finally { h.syncing = false; }
}

export function toggleFullScreen(h) {
    if (!h || h.disposed) return;
    setFullScreen(h, !isHandleFullScreen(h));
}

const FONT_LOAD_HOOKS = Symbol.for('rune.fontLoadHooks');
const MAX_MEASURE_CACHE = 2048;
const CSS_GENERIC_FAMILIES = new Set([
    'system-ui', 'sans-serif', 'serif', 'monospace',
    'ui-sans-serif', 'ui-monospace', 'ui-serif', 'ui-rounded',
    'emoji', 'math', 'fangsong', '-apple-system', 'blinkmacsystemfont',
]);

function cleanFontName(raw) {
    return String(raw ?? '').replace(/[\u0000-\u001f\u007f-\u009f"'\\;{}<>]/g, '').trim();
}

function formatFontFamilyToken(raw) {
    const clean = cleanFontName(raw);
    if (!clean) return '';
    return CSS_GENERIC_FAMILIES.has(clean.toLowerCase()) ? clean : `"${clean}"`;
}

function formatFontFamilyList(list, generic) {
    const seen = new Set();
    const tokens = [];
    for (const part of String(list ?? '').split(',')) {
        const tok = formatFontFamilyToken(part);
        if (!tok) continue;
        const key = tok.toLowerCase();
        if (seen.has(key)) continue;
        seen.add(key);
        tokens.push(tok);
    }
    if (!seen.has(generic)) tokens.push(generic);
    return tokens.join(',');
}

function resolvedFamilyCss(h, name) {
    const sans = h.sansCss || 'sans-serif';
    const mono = h.monoCss || 'monospace';
    if (name === 'sans') return sans;
    if (name === 'mono') return mono;
    const tok = formatFontFamilyToken(name);
    return tok ? `${tok},${sans}` : sans;
}

function getMeasureCtx(h) {
    if (h.measureCtx !== undefined) return h.measureCtx;
    let ctx = null;
    try {
        if (typeof OffscreenCanvas === 'function') {
            ctx = new OffscreenCanvas(1, 1).getContext('2d');
        } else if (typeof document !== 'undefined' && typeof document.createElement === 'function') {
            const c = document.createElement('canvas');
            if (c && typeof c.getContext === 'function') {
                c.width = 1;
                c.height = 1;
                ctx = c.getContext('2d');
            }
        }
    } catch {
        ctx = null;
    }
    h.measureCtx = (ctx && typeof ctx.measureText === 'function') ? ctx : null;
    return h.measureCtx;
}

function round3(v) {
    const r = Math.round(v * 1000) / 1000;
    return r === 0 ? 0 : r;
}

function calibrateLetterSpacing(h, text, fs, fontArr, targetW) {
    const baseTracking = fontArr ? (fontArr[3] || 0) : 0;
    if (!(targetW > 0) || !(fs > 0) || !text) return baseTracking;
    let measuredText = String(text).replace(/[\r\n]+$/, '').replace(/[ \t]+$/, '');
    if (!measuredText) return baseTracking;
    const textTransform = fontArr ? fontArr[6] : undefined;
    if (textTransform === 'uppercase') measuredText = measuredText.toUpperCase();
    else if (textTransform === 'lowercase') measuredText = measuredText.toLowerCase();
    else if (textTransform === 'capitalize') measuredText = measuredText.replace(/\b\w/g, ch => ch.toUpperCase());
    const len = Array.from(measuredText).length;
    if (len <= 1) return baseTracking;
    const ctx = getMeasureCtx(h);
    if (!ctx) return baseTracking;
    const fam = resolvedFamilyCss(h, fontArr ? fontArr[0] : 'sans');
    const weight = fontArr ? fontArr[1] : 400;
    const italic = fontArr ? !!fontArr[4] : false;
    const fontSpec = `${italic ? 'italic ' : ''}${weight} ${fs}px ${fam}`;
    let cache = h.measureCache;
    const cacheKey = `${fontSpec}\0${measuredText}`;
    let rawW = cache ? cache.get(cacheKey) : undefined;
    if (rawW === undefined) {
        ctx.font = fontSpec;
        if ('letterSpacing' in ctx) ctx.letterSpacing = '0px';
        const w = ctx.measureText(measuredText)?.width;
        if (!(typeof w === 'number' && Number.isFinite(w) && w > 0)) return baseTracking;
        rawW = w;
        if (!cache) { cache = new Map(); h.measureCache = cache; }
        if (cache.size >= MAX_MEASURE_CACHE) {
            cache.delete(cache.keys().next().value);
        }
        cache.set(cacheKey, rawW);
    } else {
        cache.delete(cacheKey);
        cache.set(cacheKey, rawW);
    }
    const gaps = len - 1;
    const diff = targetW - (rawW + gaps * baseTracking);
    if (Math.abs(diff) <= 0.35) return baseTracking;
    const delta = Math.max(-2, Math.min(4, diff / gaps));
    return round3(baseTracking + delta);
}

function updateCalibratedRuns(h, el) {
    const entries = el._calRuns;
    if (!entries) return;
    for (const entry of entries) {
        const ls = calibrateLetterSpacing(h, entry.text, entry.fs, entry.font, entry.targetW);
        if (entry.ls !== ls) {
            entry.ls = ls;
            entry.node.style.cssText = `${entry.before}${ls}${entry.after}`;
        }
    }
}

function recalibrateA11yNodes(h) {
    if (!h.a11yCalibrated?.size) return;
    for (const el of h.a11yCalibrated) {
        const cal = el._calItem;
        if (!cal || (el._a11yKey !== undefined && h.a11yNodes.get(el._a11yKey) !== el)) {
            h.a11yCalibrated.delete(el);
            delete el._calItem;
            continue;
        }
        const { item, origin } = cal;
        const css = itemStyle(h, item, origin);
        if (el._css !== css) { el._css = css; el.style.cssText = css; }
        if (item.u?.length && !el._autoTextbox && el._calRuns) {
            updateCalibratedRuns(h, el);
        }
    }
}

function onA11yFontsChanged(h) {
    if (!h || h.disposed) return;
    h.a11yFontGen = (h.a11yFontGen || 0) + 1;
    if (h.measureCache) h.measureCache.clear();
    if (!h.a11yCalibrated?.size || h.a11yRecalPending) return;
    h.a11yRecalPending = true;
    queueMicrotask(() => {
        h.a11yRecalPending = false;
        if (!h.disposed) recalibrateA11yNodes(h);
    });
}

// The sans and mono slots' families (CSS lists): the mirror's text sets in them (`family`).
export function syncFamilies(h, sans, mono) {
    const nextSans = formatFontFamilyList(sans, 'sans-serif');
    const nextMono = formatFontFamilyList(mono, 'monospace');
    h.a11y.style.setProperty('--rune-sans', nextSans);
    h.a11y.style.setProperty('--rune-mono', nextMono);
    if (h.sansCss !== nextSans || h.monoCss !== nextMono) {
        h.sansCss = nextSans;
        h.monoCss = nextMono;
        onA11yFontsChanged(h);
    }
}

// A pop-up menu (`Tx::popup_menu`, a field's menu with its spelling suggestions, selected
// text's Copy) as the page's own elements: `role="menu"` with keyboard, pointer and screen
// reader use, top-left at window point (x, y) of the canvas, at least `minWidth` wide, light or
// dark as the window draws, with what the menu's `style` (`PopupMenuStyle`) sets in place of
// those defaults. A pick or a dismissal is sent once: `{ kind: 'menu', id }`, `id` null when
// dismissed.
export function showMenu(h, json, x, y, minWidth, dark) {
    const document = handleDoc(h);
    const window = handleWin(h);
    closeMenu(h, false);
    const spec = JSON.parse(json);
    const box = h.canvas.getBoundingClientRect();
    const isTextMenu = Boolean(spec.textMenu);
    const isTouch = Boolean(spec.touch) || h.lastPointerType === 'touch';
    const isTouchTextMenu = isTextMenu && isTouch;
    const activeEl = activeElementIn(h);
    const keepInputFocus = isTouchTextMenu && Boolean(
        h.key || h.appIme || (activeEl && (activeEl.tagName === 'TEXTAREA' || activeEl.tagName === 'INPUT'))
    );
    const hasAnchorRect = isTouchTextMenu
        && Number.isFinite(spec.anchorX) && Number.isFinite(spec.anchorY)
        && Number.isFinite(spec.anchorW) && Number.isFinite(spec.anchorH);
    // Matches the 28 px vertical reach of the start/end touch-handle hit boxes in syncTouchHandles.
    const TOUCH_HANDLE_CLEARANCE = 28;
    const style = spec.style || {};
    const overrides = Object.fromEntries(['bg', 'fg', 'muted', 'line', 'hover'].filter(k => /^#[0-9a-f]{8}$/i.test(style[k])).map(k => [k, style[k]]));
    const colors = Object.assign(dark
        ? { bg: '#2b2b2b', fg: '#f2f2f2', muted: '#8f8f8f', line: '#454545', hover: '#3d3d3d' }
        : { bg: '#ffffff', fg: '#1a1a1a', muted: '#8c8c8c', line: '#e0e0e0', hover: '#ebebeb' },
        overrides);
    // Default badge foregrounds meet WCAG AA (>= 4.5:1) against both the chip fill (`hover`)
    // and menu background (`bg`): #616161 (5.20:1 / 6.19:1) light, #b3b3b3 (5.18:1 / 6.75:1) dark.
    const badgeFg = overrides.muted ?? (dark ? '#b3b3b3' : '#616161');
    const len = (k, fallback) => Number.isFinite(style[k]) && style[k] >= 0 ? style[k] : fallback;
    const pad = len('padding', 4), radius = len('radius', 8), itemRadius = len('itemRadius', 4);
    const menus = [];
    let answered = false;
    const answer = (id, refocus = true) => {
        if (answered) return;
        answered = true;
        if (h.preserveHostFocus) {
            closeMenu(h, false);
            h.send({ kind: 'menu', id }, () => {
                if (h.disposed || typeof h.menu?.done === 'function' || !refocus) return;
                if (h.key || h.appIme || h.runeFocused) activate(h);
                else releaseHostFocus(h, activeElementIn(h));
            });
            return;
        }
        closeMenu(h, refocus);
        h.send({ kind: 'menu', id });
    };
    const open = (spec, left, top, min, parentItem) => {
        const vp = visualViewportBox(window);
        const maxH = Math.max(40, Math.floor(vp.height - 8));
        const menu = document.createElement('div');
        menu.setAttribute('data-rune-menu', '');
        menu.setAttribute('role', 'menu');
        menu.tabIndex = -1;
        menu.style.cssText = `position:fixed;left:0;top:0;z-index:2147483647;box-sizing:border-box;min-width:${Math.max(min, 160)}px;max-height:${maxH}px;overflow-y:auto;padding:${pad}px;margin:0;background:${colors.bg};color:${colors.fg};border:1px solid ${colors.line};border-radius:${radius}px;box-shadow:0 4px 16px rgba(0,0,0,.18);font:13px/18px system-ui,sans-serif;user-select:none;-webkit-user-select:none;outline:none`;
        // The style's font as properties of their own, set after the defaults: a family the
        // browser can't parse (an unclosed quote) is rejected alone, keeping the default family,
        // size and line height and every other declaration.
        if (Number.isFinite(style.fontSize) && style.fontSize > 0) menu.style.fontSize = `${style.fontSize}px`;
        if (Number.isFinite(style.lineHeight) && style.lineHeight > 0) menu.style.lineHeight = `${style.lineHeight}px`;
        if (typeof style.fontFamily === 'string' && style.fontFamily) menu.style.fontFamily = style.fontFamily;
        const rows = [];
        for (const entry of spec.items) {
            if (entry.separator) {
                const sep = document.createElement('div');
                sep.setAttribute('role', 'separator');
                sep.style.cssText = `height:1px;margin:4px 0;background:${colors.line}`;
                menu.append(sep);
                continue;
            }
            const row = document.createElement('div');
            const sub = entry.menu;
            const enabled = entry.enabled !== false;
            row.setAttribute('role', entry.checked ? 'menuitemcheckbox' : 'menuitem');
            if (entry.checked !== undefined && !sub) row.setAttribute('aria-checked', String(!!entry.checked));
            if (!enabled) row.setAttribute('aria-disabled', 'true');
            if (sub) row.setAttribute('aria-haspopup', 'menu');
            row.tabIndex = -1;
            row.style.cssText = `display:flex;align-items:center;gap:16px;padding:4px 10px 4px 26px;border-radius:${itemRadius}px;position:relative;cursor:default;white-space:nowrap;color:${enabled ? colors.fg : colors.muted};outline:none`;
            const title = document.createElement('span');
            title.style.flex = '1';
            title.textContent = sub ? entry.submenu : entry.title;
            row.append(title);
            if (entry.checked) {
                const tick = document.createElement('span');
                tick.textContent = '✓';
                tick.setAttribute('aria-hidden', 'true');
                tick.style.cssText = 'position:absolute;left:9px';
                row.append(tick);
            }
            const isMac = typeof navigator !== 'undefined' && typeof navigator.platform === 'string' && navigator.platform.startsWith('Mac');
            const rawKeyEq = !sub && typeof entry.keyEquivalent === 'string' && entry.keyEquivalent.length > 0 ? entry.keyEquivalent : null;
            const rawHint = !sub && typeof entry.shortcutHint === 'string' && entry.shortcutHint.length > 0 ? entry.shortcutHint : null;
            if (rawKeyEq) {
                const ariaMap = {
                    ctrl: 'Control', alt: 'Alt', shift: 'Shift', super: 'Meta',
                    mod: isMac ? 'Meta' : 'Control',
                    escape: 'Escape', enter: 'Enter', tab: 'Tab', backspace: 'Backspace',
                    delete: 'Delete', insert: 'Insert', home: 'Home', end: 'End',
                    pageup: 'PageUp', pagedown: 'PageDown', space: 'Space',
                    left: 'ArrowLeft', right: 'ArrowRight', up: 'ArrowUp', down: 'ArrowDown',
                    printscreen: 'PrintScreen',
                };
                const ariaTokens = rawKeyEq.split('+').filter(Boolean).map(tok => {
                    const low = tok.toLowerCase();
                    if (ariaMap[low]) return ariaMap[low];
                    if (low.length === 1 || /^f\d+$/.test(low)) return low.toUpperCase();
                    return tok;
                });
                if (ariaTokens.length > 0) row.setAttribute('aria-keyshortcuts', ariaTokens.join('+'));
            }
            let displayShortcut = rawHint;
            if (!displayShortcut && rawKeyEq) {
                const keyMap = isMac
                    ? { ctrl: '⌃', alt: '⌥', shift: '⇧', super: '⌘', mod: '⌘', escape: '⎋', enter: '↩', tab: '⇥', backspace: '⌫', delete: '⌦', space: 'Space', left: '←', right: '→', up: '↑', down: '↓', pageup: '⇞', pagedown: '⇟', home: '↖', end: '↘' }
                    : { ctrl: 'Ctrl', alt: 'Alt', shift: 'Shift', super: 'Super', mod: 'Ctrl', escape: 'Esc', enter: 'Enter', tab: 'Tab', backspace: 'Backspace', delete: 'Del', insert: 'Ins', space: 'Space', left: 'Left', right: 'Right', up: 'Up', down: 'Down', pageup: 'PageUp', pagedown: 'PageDown', home: 'Home', end: 'End', printscreen: 'PrtSc' };
                const parts = rawKeyEq.split('+').filter(Boolean).map(tok => {
                    const low = tok.toLowerCase();
                    if (keyMap[low]) return keyMap[low];
                    if (low.length === 1 || /^f\d+$/.test(low)) return low.toUpperCase();
                    return tok.charAt(0).toUpperCase() + tok.slice(1);
                });
                displayShortcut = parts.join(isMac ? '' : '+');
            }
            if ((displayShortcut && !isTouch) || sub) {
                const hint = document.createElement('span');
                hint.setAttribute('aria-hidden', 'true');
                hint.textContent = sub ? '›' : displayShortcut;
                hint.style.color = colors.muted;
                row.append(hint);
            }
            const descParts = [];
            if (rawHint) descParts.push(rawHint);
            if (typeof entry.badge === 'string' && entry.badge.length > 0) {
                const badge = document.createElement('span');
                badge.setAttribute('data-rune-menu-badge', '');
                badge.setAttribute('aria-hidden', 'true');
                badge.textContent = entry.badge;
                badge.style.cssText = `font-size:11px;line-height:14px;padding:1px 5px;border-radius:3px;color:${badgeFg};background:${colors.hover};border:1px solid ${colors.line}`;
                descParts.push(entry.badge);
                row.append(badge);
            }
            if (descParts.length > 0) {
                row.setAttribute('aria-description', descParts.join(', '));
            }
            const item = { row, enabled, sub, id: entry.id };
            rows.push(item);
            row.addEventListener('pointerenter', () => focusRow(item, true));
            row.addEventListener('mousedown', (event) => { if (keepInputFocus) event.preventDefault(); });
            row.addEventListener('click', (event) => {
                event.preventDefault();
                if (!enabled) return;
                if (sub) { openSub(item); return; }
                answer(entry.id);
            });
            menu.append(row);
        }
        document.body.append(menu);
        // Inside the visible viewport (`window.visualViewport` when present, so menus stay clear
        // of mobile soft keyboards and pinch-zoomed edges): flipped left of the parent item, or
        // up, where it would overflow.
        const r = menu.getBoundingClientRect();
        const minL = vp.left + 4, maxR = vp.right - 4;
        const minT = vp.top + 4, maxB = vp.bottom - 4;
        let l = left, t = top;
        if (!parentItem && isTouchTextMenu) {
            const ax = box.left + (hasAnchorRect ? spec.anchorX : x);
            const ay = box.top + (hasAnchorRect ? spec.anchorY : y);
            const aw = hasAnchorRect ? Math.max(0, spec.anchorW) : 0;
            const ah = hasAnchorRect ? Math.max(0, spec.anchorH) : 0;
            l = aw > 0 ? ax + (aw - r.width) * 0.5 : ax;
            if (l + r.width > maxR) l = maxR - r.width;
            const above = ay - r.height - TOUCH_HANDLE_CLEARANCE;
            const below = ay + ah + TOUCH_HANDLE_CLEARANCE;
            if (above >= minT) t = above;
            else if (below + r.height <= maxB) t = below;
            else t = (ay - minT >= maxB - (ay + ah)) ? minT : Math.max(minT, maxB - r.height);
        } else {
            if (l + r.width > maxR) l = parentItem ? parentItem.row.getBoundingClientRect().left - r.width + 4 : maxR - r.width;
            // A menu at a point opens upward from it where it would run off the bottom, as a context
            // menu does; a submenu moves up.
            if (t + r.height > maxB) t = Math.max(minT, parentItem || top - r.height < minT ? maxB - r.height : top - r.height);
        }
        menu.style.left = `${Math.max(minL, l)}px`;
        menu.style.top = `${Math.max(minT, t)}px`;
        const level = { menu, rows, active: null, child: null, parentItem };
        menus.push(level);
        const focusRow = (item, fromPointer) => {
            for (const m of menus) if (m.rows.includes(item)) {
                if (m.active) m.active.row.style.background = '';
                m.active = item;
                if (item.enabled) item.row.style.background = colors.hover;
                if (!(keepInputFocus && fromPointer)) item.row.focus({ preventScroll: true });
                // Leaving a submenu's item for another closes the submenu.
                if (m.child && m.child.parentItem !== item) closeFrom(menus.indexOf(m) + 1);
                if (fromPointer && item.sub && item.enabled) openSub(item);
            }
        };
        level.focusRow = focusRow;
        return level;
    };
    const closeFrom = (k) => {
        while (menus.length > k) {
            const m = menus.pop();
            m.menu.remove();
            if (menus.length) menus[menus.length - 1].child = null;
        }
    };
    const openSub = (item) => {
        const parent = menus.find(m => m.rows.includes(item));
        if (!parent || parent.child?.parentItem === item) return parent?.child;
        closeFrom(menus.indexOf(parent) + 1);
        const r = item.row.getBoundingClientRect();
        const child = open(item.sub, r.right - 4, r.top - pad - 1, 0, item);
        parent.child = child;
        return child;
    };
    const top = open(spec, box.left + x, box.top + y, minWidth, null);
    const selected = spec.selected && top.rows.find(r => r.id === spec.selected);
    // A positioned menu puts its selected item over the point, as a pop-up button opens,
    // clamped inside the visible viewport.
    if (selected) {
        const vp = visualViewportBox(window);
        const topRect = top.menu.getBoundingClientRect();
        const dy = selected.row.getBoundingClientRect().top - topRect.top;
        const minT = vp.top + 4;
        const maxT = Math.max(minT, vp.bottom - 4 - topRect.height);
        top.menu.style.top = `${Math.min(maxT, Math.max(minT, box.top + y - dy))}px`;
    }
    if (h.preserveHostFocus) rememberHostFocus(h);
    const step = (level, by) => {
        const live = level.rows.filter(r => r.enabled);
        if (!live.length) return;
        const at = live.indexOf(level.active);
        level.focusRow(live[(at + by + live.length) % live.length], false);
    };
    const onKey = (event) => {
        const level = menus[menus.length - 1];
        const k = event.key;
        if (keepInputFocus && !event.ctrlKey && !event.metaKey && !event.altKey
            && (k.length === 1 || k === 'Backspace' || k === 'Delete' || (k === 'Enter' && !level.active))) {
            answer(null, false);
            return;
        }
        if (k === 'Escape' || k === 'Tab') {
            if (menus.length > 1 && k === 'Escape') { closeFrom(menus.length - 1); menus[menus.length - 1].active?.row.focus(); }
            else answer(null);
        } else if (k === 'ArrowDown') step(level, 1);
        else if (k === 'ArrowUp') step(level, -1);
        else if (k === 'Home') { level.active = null; step(level, 1); }
        else if (k === 'End') { level.active = null; step(level, -1); }
        else if (k === 'ArrowRight' && level.active?.sub) { const child = openSub(level.active); if (child) step(child, 1); }
        else if (k === 'ArrowLeft' && menus.length > 1) { closeFrom(menus.length - 1); menus[menus.length - 1].active?.row.focus(); }
        else if ((k === 'Enter' || k === ' ') && level.active?.enabled) {
            if (level.active.sub) { const child = openSub(level.active); if (child) step(child, 1); }
            else answer(level.active.id);
        } else if (k.length === 1 && /\S/.test(k)) {
            const live = level.rows.filter(r => r.enabled);
            const from = live.indexOf(level.active);
            const hit = [...live.slice(from + 1), ...live.slice(0, from + 1)].find(r => r.row.textContent.trim().toLowerCase().startsWith(k.toLowerCase()));
            if (hit) level.focusRow(hit, false);
        } else return;
        event.preventDefault();
        event.stopPropagation();
    };
    const onDown = (event) => {
        if (!menus.some(m => m.menu.contains(event.target))) {
            const outsideHost = h.preserveHostFocus && !ownsBridgeTarget(h, event.target);
            const onTouchHandle = !!(h.touchHandles?.root && typeof h.touchHandles.root.contains === 'function'
                && event.target && h.touchHandles.root.contains(event.target));
            if (outsideHost) h.priorHostFocus = null;
            answer(null, !outsideHost && !onTouchHandle);
            if (outsideHost) h.clearMods?.();
        }
    };
    const onWindowBlur = () => answer(null, !h.preserveHostFocus);
    const onResize = () => answer(null, true);
    document.addEventListener('keydown', onKey, true);
    document.addEventListener('pointerdown', onDown, true);
    window.addEventListener('blur', onWindowBlur);
    window.addEventListener('resize', onResize);
    const menuEntry = { menus, done: () => {
        document.removeEventListener('keydown', onKey, true);
        document.removeEventListener('pointerdown', onDown, true);
        window.removeEventListener('blur', onWindowBlur);
        window.removeEventListener('resize', onResize);
        for (const m of menus) m.menu.remove();
        menus.length = 0;
    } };
    // Register h.menu before focusing so synchronous blur/focusout listeners see the menu as owned.
    h.menu = menuEntry;
    if (!keepInputFocus) {
        top.menu.focus({ preventScroll: true });
        if (selected && h.menu === menuEntry) top.focusRow(selected, false);
    }
    if (h.clickThroughEmpty) updateClickThrough(h, false);
}

// Takes the menu down; `refocus` gives the focused field or canvas its focus back, as a closing
// menu does.
function closeMenu(h, refocus) {
    if (typeof h.menu?.done !== 'function') return;
    const menu = h.menu;
    h.menu = null;
    menu.done();
    if (h.clickThroughEmpty) updateClickThrough(h, false);
    if (refocus) {
        if (h.preserveHostFocus && !h.key && !h.appIme && !h.runeFocused) releaseHostFocus(h, activeElementIn(h));
        else activate(h);
    }
}

// The app went away or the menu was answered by Rune itself: no answer is sent.
export function hideMenu(h) {
    closeMenu(h, false);
}

// Whether Rune claimed the wheel or trackpad gesture it just heard.
export function syncWheel(h, used) {
    h.wheelUsed = Boolean(used);
}

// Consumes the oldest queued `WheelEvent` metadata whose `deltaMode` equals `expectedMode`
// (`0` = `DOM_DELTA_PIXEL`, `1` = `DOM_DELTA_LINE`) and logical delta `(-deltaX, -deltaY)`
// matches `(expectedDeltaX, expectedDeltaY)` within `0.05`, discarding any older unmatched/stale
// entries ahead of the match. Writes `[deltaMode, deltaX, deltaY, wheelDeltaX, wheelDeltaY]`
// into `out` (plus canvas-relative CSS-pixel `[x, y]` into `out[5..7]` when `out.length >= 7`,
// `NaN` for absent fields) and returns `true` on match, or writes `NaN`s and returns `false`.
export function takeWheelMeta(h, expectedDeltaX, expectedDeltaY, out, expectedMode = 0) {
    const clearOut = () => {
        if (out && out.length >= 5) {
            out[0] = Number.NaN;
            out[1] = Number.NaN;
            out[2] = Number.NaN;
            out[3] = Number.NaN;
            out[4] = Number.NaN;
            if (out.length >= 7) {
                out[5] = Number.NaN;
                out[6] = Number.NaN;
            }
        }
    };
    const queue = h?.wheelMetaQueue;
    if (!queue || queue.length === 0 || !Number.isFinite(expectedDeltaX) || !Number.isFinite(expectedDeltaY)) {
        clearOut();
        return false;
    }
    let matchIdx = -1;
    for (let i = 0; i < queue.length; i++) {
        const entry = queue[i];
        if (!entry.reached && entry.event?.eventPhase === 0) {
            entry.reached = true;
            clearWheelMetaEntry(entry);
            queue.splice(i, 1);
            i--;
            continue;
        }
        if (entry.mode === expectedMode
            && Math.abs(-entry.dx - expectedDeltaX) <= WHEEL_META_DELTA_EPS
            && Math.abs(-entry.dy - expectedDeltaY) <= WHEEL_META_DELTA_EPS) {
            matchIdx = i;
            break;
        }
    }
    if (matchIdx < 0) {
        clearOut();
        return false;
    }
    const meta = queue[matchIdx];
    for (let i = 0; i <= matchIdx; i++) {
        queue[i].reached = true;
        clearWheelMetaEntry(queue[i]);
    }
    queue.splice(0, matchIdx + 1);
    if (out && out.length >= 5) {
        out[0] = meta.mode;
        out[1] = meta.dx;
        out[2] = meta.dy;
        out[3] = meta.wdx;
        out[4] = meta.wdy;
        if (out.length >= 7) {
            out[5] = meta.x;
            out[6] = meta.y;
        }
    }
    return true;
}

// Whether a Rune `on_magnify` or `on_rotate` handler claimed the Safari `gesturestart` it just heard.
export function syncGesture(h, used) {
    if (h?.gesture?.kind === 'probing') h.gesture.claimed = !!used;
}

// Whether a Rune handler consumed the keydown it just heard.
export function syncKey(h, used) {
    h.keyUsed = !!used;
}

// Signals that the Tab keydown just dispatched exited Rune focus at a boundary under
// `preserve_host_focus(true)` so the bridge hands DOM focus off to the browser's native Tab flow.
export function syncTabExit(h) {
    if (!h.disposed) h.tabExiting = true;
}

// Drop effect chosen synchronously by a hit-tested Rune drop target during `dragenter`/`dragover`.
export function syncDrop(h, effect) {
    h.dropEffect = String(effect || '');
}

// Whether a hit-tested Rune drop target claimed the `file_drop` event it just heard.
export function syncDropClaimed(h, claimed) {
    h.dropClaimed = !!claimed;
}

// Vertical CSS shift (px, >= 0) to lift a focused field into the visible part of `visualViewport`
// when the on-screen keyboard shrinks only the visual viewport (iOS Safari, Android Chrome default
// `resizes-visual`) and the app does not manage keyboard layout itself via `Cx::keyboard_inset`
// or `Cx::visible_viewport`.
function keyboardShift(h) {
    if (h.embedded || h.page || h.appHandlesKeyboard || (!h.key && !h.appIme) || !h.caret || !h.visualViewport) return 0;
    const { top: visTop, bottom: visBottom, layoutH } = h.visualViewport;
    const coveredBottom = Math.max(0, layoutH - visBottom);
    if (coveredBottom <= 1) return 0;
    const pad = 16;
    const caretTop = h.caret[1];
    const caretBottom = caretTop + h.caret[3];
    const need = caretBottom + pad - visBottom;
    if (need <= 0) return 0;
    const maxKeepTop = Math.max(0, caretTop - (visTop + pad));
    return Math.min(need, maxKeepTop, coveredBottom);
}

const REALIGN_BACKOFF_MS = [120, 350];

function cancelViewportRealign(h) {
    if (h.realignRaf) {
        const cafHost = cafHostOf(handleWin(h));
        if (typeof cafHost.cancelAnimationFrame === 'function') cafHost.cancelAnimationFrame(h.realignRaf);
        else clearTimeout(h.realignRaf);
        h.realignRaf = 0;
    }
    if (h.realignTimer) {
        clearTimeout(h.realignTimer);
        h.realignTimer = 0;
    }
}

function readViewportDrift(h, win) {
    const sx = win.scrollX;
    const sy = win.scrollY;
    const scrollDrifted = (Number.isFinite(sy) && Math.abs(sy) > 0.5)
        || (Number.isFinite(sx) && Math.abs(sx) > 0.5);
    const v = win.visualViewport;
    const scale = v && typeof v.scale === 'number' && Number.isFinite(v.scale) && v.scale > 0 ? v.scale : 1;
    const layoutH = Number.isFinite(win.innerHeight) && win.innerHeight > 0
        ? win.innerHeight
        : (Number.isFinite(globalThis.innerHeight) && globalThis.innerHeight > 0 ? globalThis.innerHeight : 0);
    const vh = v && typeof v.height === 'number' && Number.isFinite(v.height) && v.height > 0 ? v.height : 0;
    const keyboardClosed = !v || layoutH <= 0 || vh <= 0 || (layoutH - vh * scale) <= 80;
    const vvOffsetDrifted = !!(v && (
        (typeof v.offsetTop === 'number' && Number.isFinite(v.offsetTop) && Math.abs(v.offsetTop) > 0.5)
        || (typeof v.offsetLeft === 'number' && Number.isFinite(v.offsetLeft) && Math.abs(v.offsetLeft) > 0.5)
    ));
    const vvDrifted = keyboardClosed && (vvOffsetDrifted || h.viewportDisplaced);
    return { scrollDrifted, vvDrifted, keyboardClosed, scale };
}

function hasActiveTouchOrPointer(h) {
    return h.pressedPointers.size > 0
        || h.activeTouchId !== null
        || h.activeTouchIds.size > 0
        || h.activePointerIds.size > 0;
}

function attemptViewportScrollReset(h, win) {
    h.resettingScroll = true;
    try {
        win.scrollTo(0, 0);
    } finally {
        h.resettingScroll = false;
    }
    h.viewportDisplaced = false;
}

function scheduleViewportRealign(h) {
    if (h.realignRaf || h.realignTimer || h.realignExhausted) return;
    const runShot = nextDelayIdx => {
        if (h.resettingScroll) return;
        if (!h.appHandlesKeyboard || h.embedded || h.page || h.clickThroughEmpty || h.disposed) {
            cancelViewportRealign(h);
            h.realignExhausted = false;
            return;
        }
        const win = handleWin(h);
        if (!win || typeof win.scrollTo !== 'function') {
            cancelViewportRealign(h);
            h.realignExhausted = false;
            return;
        }
        const before = readViewportDrift(h, win);
        if (!before.keyboardClosed) h.realignExhausted = false;
        if (before.scale > 1.01 || (!before.scrollDrifted && !before.vvDrifted)) {
            cancelViewportRealign(h);
            h.realignExhausted = false;
            return;
        }
        if (hasActiveTouchOrPointer(h)) {
            cancelViewportRealign(h);
            return;
        }
        attemptViewportScrollReset(h, win);
        if (h.disposed || !h.appHandlesKeyboard || h.embedded || h.page || h.clickThroughEmpty) {
            cancelViewportRealign(h);
            h.realignExhausted = false;
            return;
        }
        const after = readViewportDrift(h, win);
        if (!after.keyboardClosed) h.realignExhausted = false;
        if (after.scale > 1.01 || (!after.scrollDrifted && !after.vvDrifted)) {
            cancelViewportRealign(h);
            h.realignExhausted = false;
            return;
        }
        if (nextDelayIdx < REALIGN_BACKOFF_MS.length) {
            h.realignTimer = setTimeout(() => {
                h.realignTimer = 0;
                runShot(nextDelayIdx + 1);
            }, REALIGN_BACKOFF_MS[nextDelayIdx]);
        } else {
            h.realignExhausted = true;
        }
    };
    const onRaf = () => {
        h.realignRaf = 0;
        runShot(0);
    };
    const rafHost = rafHostOf(handleWin(h));
    if (typeof rafHost.requestAnimationFrame === 'function') {
        h.realignRaf = rafHost.requestAnimationFrame(onRaf);
    } else {
        h.realignRaf = setTimeout(onRaf, 0);
    }
}

// Corrects iOS Safari document `window.scrollY` drift and stuck `visualViewport.offsetTop` pan
// when a full-window app manages its own keyboard layout (`appHandlesKeyboard`), guarded by a
// sub-pixel deadband, pinch-zoom exclusion, pointer deferral, per-episode retry cap, and re-entrancy lock.
function resetAppScrollDrift(h) {
    if (h.resettingScroll) return;
    if (!h.appHandlesKeyboard || h.embedded || h.page || h.clickThroughEmpty || h.disposed) {
        cancelViewportRealign(h);
        h.realignExhausted = false;
        return;
    }
    const win = handleWin(h);
    if (!win || typeof win.scrollTo !== 'function') {
        cancelViewportRealign(h);
        h.realignExhausted = false;
        return;
    }
    const before = readViewportDrift(h, win);
    if (!before.keyboardClosed) h.realignExhausted = false;
    if (before.scale > 1.01 || (!before.scrollDrifted && !before.vvDrifted)) {
        cancelViewportRealign(h);
        h.realignExhausted = false;
        return;
    }
    if (hasActiveTouchOrPointer(h)) {
        cancelViewportRealign(h);
        return;
    }
    if (h.realignRaf || h.realignTimer || h.realignExhausted) return;
    attemptViewportScrollReset(h, win);
    if (h.disposed || !h.appHandlesKeyboard || h.embedded || h.page || h.clickThroughEmpty) {
        cancelViewportRealign(h);
        h.realignExhausted = false;
        return;
    }
    const after = readViewportDrift(h, win);
    if (!after.keyboardClosed) h.realignExhausted = false;
    if (after.scale > 1.01 || (!after.scrollDrifted && !after.vvDrifted)) {
        cancelViewportRealign(h);
        h.realignExhausted = false;
        return;
    }
    scheduleViewportRealign(h);
}

function applyKeyboardShift(h) {
    if (h.pressedPointers.size > 0) return;
    resetAppScrollDrift(h);
    const shift = keyboardShift(h);
    const prev = h.keyboardShiftY || 0;
    if (Math.abs(shift - prev) < 0.5) return;
    h.keyboardShiftY = shift;
    const value = shift > 0 ? `translate3d(0, ${-shift}px, 0)` : '';
    const sibling = h.canvas.previousElementSibling;
    const isUnderlayCpu = sibling?.hasAttribute?.('data-rune-cpu') && !sibling?.hasAttribute?.('data-rune-canvas');
    const targets = isUnderlayCpu ? [h.canvas, sibling, h.a11y] : [h.canvas, h.a11y];
    if (h.focusContainer) targets.push(h.focusContainer);
    if (h.webImages) targets.push(h.webImages);
    if (h.nativeViews) targets.push(h.nativeViews);
    if (h.nativeViewsUnder) targets.push(h.nativeViewsUnder);
    if (h.nativeViewsShield) targets.push(h.nativeViewsShield);
    for (const target of targets) target.style.transform = value;
    placeCaretFields(h);
}

// Visible viewport box in `position: fixed` (layout-viewport) CSS coordinates, preferring
// `window.visualViewport` when available so popup menus stay clear of mobile software keyboards
// and pinch-zoomed viewport edges.
function visualViewportBox(win = globalThis.window) {
    const iw = Number.isFinite(win?.innerWidth) ? win.innerWidth : globalThis.innerWidth;
    const ih = Number.isFinite(win?.innerHeight) ? win.innerHeight : globalThis.innerHeight;
    const layoutW = Number.isFinite(iw) && iw > 0 ? iw : 0;
    const layoutH = Number.isFinite(ih) && ih > 0 ? ih : 0;
    const v = win?.visualViewport;
    if (v && Number.isFinite(v.width) && v.width > 0 && Number.isFinite(v.height) && v.height > 0) {
        const left = Number.isFinite(v.offsetLeft) ? Math.max(0, v.offsetLeft) : 0;
        const top = Number.isFinite(v.offsetTop) ? Math.max(0, v.offsetTop) : 0;
        const right = layoutW > 0 ? Math.min(layoutW, left + v.width) : left + v.width;
        const bottom = layoutH > 0 ? Math.min(layoutH, top + v.height) : top + v.height;
        if (right > left && bottom > top) {
            return { left, top, right, bottom, width: right - left, height: bottom - top };
        }
    }
    return { left: 0, top: 0, right: layoutW, bottom: layoutH, width: layoutW, height: layoutH };
}

// Updates the unzoomed visual viewport vertical band `[top, bottom]` within `layoutH` (CSS px)
// and whether the app consumes `Cx::keyboard_inset` / `Cx::visible_viewport`. Legacy apps without
// `appHandlesKeyboard` shift covered fields upward; apps handling keyboard layout keep
// `keyboardShiftY = 0` (matching `Cx::visible_viewport` / `Cx::keyboard_inset` / `El::anchored`
// in one 1:1 coordinate frame) while resetting iOS `window.scrollY` drift.
// Passing `layoutH <= 0` or `bottom <= top` clears any active shift.
export function syncVisualViewport(h, top, bottom, layoutH, appHandlesKeyboard = false, displaced = false) {
    h.appHandlesKeyboard = !!appHandlesKeyboard;
    h.visualViewport = layoutH > 0 && bottom > top ? { top, bottom, layoutH } : null;
    h.viewportDisplaced = !!displaced;
    if (!h.appHandlesKeyboard) { cancelViewportRealign(h); h.realignExhausted = false; }
    applyKeyboardShift(h);
    if (h.key && h.domFocused && !isFieldFocused(h)) h.scheduleReconcile?.();
}

// Canvas origin in layout-viewport (`position: fixed`) CSS coordinates: embedded and page
// canvases use `getBoundingClientRect()` while full-window fixed canvases apply `keyboardShiftY`.
// `position: fixed` shares layout-viewport coordinates with the canvas under pinch-zoom, so
// `visualViewport.offsetLeft/offsetTop` is intentionally not added here.
function caretOrigin(h) {
    if (h.embedded || h.page) {
        const box = h.canvas.getBoundingClientRect();
        return [Number.isFinite(box.left) ? box.left : 0, Number.isFinite(box.top) ? box.top : 0];
    }
    return [0, -(h.keyboardShiftY || 0)];
}

function placeCaretFields(h) {
    if (!h.caret || h.fieldArmed) return;
    const [ox, oy] = caretOrigin(h);
    const rect = [h.caret[0] + ox, h.caret[1] + oy, h.caret[2], h.caret[3]];
    for (const field of [h.textarea, h.input, h.password]) placeField(field, rect);
}

// The focused field's IME area in window points: the page's own text field sits there, so an
// input method's candidate window opens beside the caret, not in the page's corner.
export function syncCaret(h, x, y, w, height) {
    h.caret = [x, y, Math.max(1, w), Math.max(1, height)];
    applyKeyboardShift(h);
    placeCaretFields(h);
}

function placeField(field, [x, y, w, height], shiftY = 0) {
    Object.assign(field.style, { left: `${x}px`, top: `${y - shiftY}px`, width: `${w}px`, height: `${height}px`, pointerEvents: 'none' });
}

function clearWheelMetaEntry(entry) {
    if (!entry) return;
    if (entry.timer) {
        clearTimeout(entry.timer);
        entry.timer = 0;
    }
    entry.event = null;
}

function removeWheelMetaEntry(h, entry) {
    clearWheelMetaEntry(entry);
    const queue = h?.wheelMetaQueue;
    if (!queue) return;
    const idx = queue.indexOf(entry);
    if (idx >= 0) queue.splice(idx, 1);
}

function markWheelMetaReached(h, event) {
    const queue = h?.wheelMetaQueue;
    if (!queue || queue.length === 0) return;
    for (let i = queue.length - 1; i >= 0; i--) {
        const entry = queue[i];
        if (entry.event === event) {
            entry.reached = true;
            clearWheelMetaEntry(entry);
            return;
        }
    }
}

function wheelCanvasPoint(canvas, event) {
    if (!canvas || !event || !Number.isFinite(event.clientX) || !Number.isFinite(event.clientY)) {
        return [Number.NaN, Number.NaN];
    }
    const r = typeof canvas.getBoundingClientRect === 'function' ? canvas.getBoundingClientRect() : null;
    if (!r || !Number.isFinite(r.left) || !Number.isFinite(r.top)) {
        return [Number.NaN, Number.NaN];
    }
    return [
        event.clientX - r.left - (canvas.clientLeft || 0),
        event.clientY - r.top - (canvas.clientTop || 0),
    ];
}

function recordWheelMeta(h, sourceEvent, dispatchEvent = sourceEvent) {
    if (!sourceEvent) return null;
    const mode = typeof sourceEvent.deltaMode === 'number' && Number.isFinite(sourceEvent.deltaMode) && sourceEvent.deltaMode >= 0
        ? Math.trunc(sourceEvent.deltaMode)
        : 0;
    if (mode !== 0 && mode !== 1) return null;
    const dx = typeof sourceEvent.deltaX === 'number' && Number.isFinite(sourceEvent.deltaX) ? sourceEvent.deltaX : 0;
    const dy = typeof sourceEvent.deltaY === 'number' && Number.isFinite(sourceEvent.deltaY) ? sourceEvent.deltaY : 0;
    const wdx = typeof sourceEvent.wheelDeltaX === 'number' && Number.isFinite(sourceEvent.wheelDeltaX) ? sourceEvent.wheelDeltaX : Number.NaN;
    const wdy = typeof sourceEvent.wheelDeltaY === 'number' && Number.isFinite(sourceEvent.wheelDeltaY) ? sourceEvent.wheelDeltaY : Number.NaN;
    const [x, y] = wheelCanvasPoint(h.canvas, sourceEvent);
    const queue = h.wheelMetaQueue;
    // Evict any earlier entries from finished wheel dispatches that never reached bubble phase
    // (e.g. stopped via `stopImmediatePropagation()` before winit's bubble listener).
    for (let i = queue.length - 1; i >= 0; i--) {
        const prev = queue[i];
        if (!prev.reached && !(prev.event?.eventPhase > 0)) {
            prev.reached = true;
            clearWheelMetaEntry(prev);
            queue.splice(i, 1);
        }
    }
    if (queue.length >= MAX_WHEEL_META) {
        const dropped = queue.shift();
        if (dropped) {
            dropped.reached = true;
            clearWheelMetaEntry(dropped);
        }
    }
    const entry = { mode, dx, dy, wdx, wdy, x, y, reached: false, event: dispatchEvent, timer: 0 };
    queue.push(entry);
    queueMicrotask(() => {
        if (entry.reached) {
            entry.event = null;
            return;
        }
        // Real browsers run a per-listener microtask checkpoint between capture and bubble on
        // trusted DOM events while `event.eventPhase > 0`; defer eviction until after dispatch.
        if (entry.event?.eventPhase > 0) {
            entry.timer = setTimeout(() => {
                entry.timer = 0;
                if (!entry.reached) removeWheelMetaEntry(h, entry);
                else entry.event = null;
            }, 0);
            return;
        }
        removeWheelMetaEntry(h, entry);
    });
    return entry;
}

// Unconditionally pin own `offsetX`/`offsetY` CSS coordinates relative to the canvas padding box
// before dispatching. On Chromium HiDPI (`devicePixelRatio > 1`), Blink's prototype getter returns
// `clientX`/`clientY` prior to `dispatchEvent()` (so a `forwarded.offsetX !== ox` check skips
// canvases at `(0, 0)`) and then divides by `devicePixelRatio` during dispatch on synthetic
// `PointerEvent` and `WheelEvent` instances.
function pinCanvasOffset(canvas, forwarded, clientX, clientY, rect) {
    const r = rect ?? canvas.getBoundingClientRect();
    const ox = clientX - r.left - (canvas.clientLeft || 0);
    const oy = clientY - r.top - (canvas.clientTop || 0);
    Object.defineProperty(forwarded, 'offsetX', { value: ox, configurable: true });
    Object.defineProperty(forwarded, 'offsetY', { value: oy, configurable: true });
}

function forwardWheelToCanvas(h, event, rect) {
    const init = {
        deltaX: event.deltaX ?? 0,
        deltaY: event.deltaY ?? 0,
        deltaZ: event.deltaZ ?? 0,
        deltaMode: event.deltaMode ?? 0,
        clientX: event.clientX ?? 0,
        clientY: event.clientY ?? 0,
        screenX: event.screenX ?? 0,
        screenY: event.screenY ?? 0,
        shiftKey: !!event.shiftKey,
        ctrlKey: !!event.ctrlKey,
        altKey: !!event.altKey,
        metaKey: !!event.metaKey,
        bubbles: false,
        cancelable: true,
    };
    const forwarded = typeof WheelEvent === 'function'
        ? new WheelEvent('wheel', init)
        : Object.assign({ type: 'wheel', defaultPrevented: false, preventDefault() { this.defaultPrevented = true; } }, init);
    pinCanvasOffset(h.canvas, forwarded, init.clientX, init.clientY, rect);
    // Stash the original event so the canvas capture listener records its legacy
    // `wheelDeltaX` / `wheelDeltaY` (which `new WheelEvent(...)` omits) and runs the same
    // capture -> bubble reachability lifecycle as direct canvas wheels.
    h.forwarding = true;
    h.forwardedWheelSource = event;
    let notCancelled;
    try { notCancelled = h.canvas.dispatchEvent(forwarded); }
    finally {
        h.forwardedWheelSource = null;
        h.forwarding = false;
    }
    if (notCancelled === false || forwarded.defaultPrevented) event.preventDefault();
}

function snapshotPointer(event) {
    return {
        pointerId: event.pointerId ?? 1,
        pointerType: event.pointerType ?? 'mouse',
        isPrimary: event.isPrimary ?? true,
        button: event.button ?? 0,
        buttons: event.buttons ?? 0,
        pressure: event.pressure ?? 0,
        clientX: event.clientX ?? 0,
        clientY: event.clientY ?? 0,
        screenX: event.screenX ?? 0,
        screenY: event.screenY ?? 0,
        shiftKey: !!event.shiftKey,
        ctrlKey: !!event.ctrlKey,
        altKey: !!event.altKey,
        metaKey: !!event.metaKey,
        timeStamp: event.timeStamp,
    };
}

function forwardPointerToCanvas(h, type, src) {
    const init = {
        pointerId: src.pointerId ?? 1,
        pointerType: src.pointerType ?? 'mouse',
        isPrimary: src.isPrimary ?? true,
        button: src.button ?? (type === 'pointermove' ? -1 : 0),
        buttons: src.buttons ?? 0,
        pressure: src.pressure ?? 0,
        clientX: src.clientX ?? 0,
        clientY: src.clientY ?? 0,
        screenX: src.screenX ?? 0,
        screenY: src.screenY ?? 0,
        shiftKey: !!src.shiftKey,
        ctrlKey: !!src.ctrlKey,
        altKey: !!src.altKey,
        metaKey: !!src.metaKey,
        bubbles: false,
        cancelable: true,
    };
    const forwarded = typeof PointerEvent === 'function'
        ? new PointerEvent(type, init)
        : Object.assign({ type, timeStamp: src.timeStamp ?? performance.now(), defaultPrevented: false, preventDefault() { this.defaultPrevented = true; } }, init);
    if (typeof src.timeStamp === 'number' && Number.isFinite(src.timeStamp) && forwarded.timeStamp !== src.timeStamp) {
        Object.defineProperty(forwarded, 'timeStamp', { value: src.timeStamp });
    }
    pinCanvasOffset(h.canvas, forwarded, init.clientX, init.clientY);
    // Synthetic PointerEvents return [] from getCoalescedEvents() in Chromium, which causes
    // winit's pointer_move_event() to drop forwarded moves unless we expose the event itself.
    if (type === 'pointermove') {
        Object.defineProperty(forwarded, 'getCoalescedEvents', { value: () => [forwarded] });
    }
    h.forwarding = true;
    try { h.canvas.dispatchEvent(forwarded); }
    finally { h.forwarding = false; }
}

function linkContains(h, a, x, y) {
    if (!a || !h.a11y.contains(a) || isA11yMasked(h, a)) return false;
    let hit = false;
    for (const r of a.getClientRects()) {
        if (x >= r.left && x < r.right && y >= r.top && y < r.bottom) { hit = true; break; }
    }
    if (!hit) return false;
    for (let p = a.parentElement; p && p !== h.a11y; p = p.parentElement) {
        const ov = p.style?.overflow;
        if ((ov === 'hidden' || ov === 'clip') && typeof p.getBoundingClientRect === 'function') {
            const c = p.getBoundingClientRect();
            if (x < c.left || x >= c.right || y < c.top || y >= c.bottom) return false;
        }
    }
    return true;
}

function ancestorTag(el, stop, tag) {
    for (let cur = el; cur && cur !== stop; cur = cur.parentElement) {
        if (cur.tagName === tag) return cur;
    }
    return null;
}

function consumeForwardedClick(h, el) {
    const fc = h.forwardedClick;
    if (!fc) return false;
    if (!fc.active && performance.now() - fc.at > 500) {
        h.forwardedClick = null;
        return false;
    }
    if (el && fc.target && fc.target !== el && !el.contains?.(fc.target)) return false;
    h.forwardedClick = null;
    return true;
}

function consumeSuppressedClick(h, ev) {
    if (h.suppressLinkClickUntil > performance.now()) {
        h.suppressLinkClickUntil = 0;
        ev.preventDefault();
        return true;
    }
    return false;
}

// Forces a synchronous style/layout commit so engines that re-hit-test for contextmenu right after
// pointerdown see the updated pointer-events box immediately.
function flushLayout(el) {
    if (typeof el?.getBoundingClientRect === 'function') el.getBoundingClientRect();
    else void el?.offsetWidth;
}

// The mirror's navigable link under (x, y), if any (both external and same-origin links, skipping
// disabled anchors and opaque non-URL action links).
function linkAt(h, x, y) {
    for (const a of h.a11y.querySelectorAll('a[href]')) {
        if (a._opaqueLink || a.getAttribute('aria-disabled') === 'true') continue;
        if (linkContains(h, a, x, y)) return a;
    }
    return null;
}

function armLink(h, a) {
    if (!a || h.hoverLink === a || a._blockLink) return;
    disarmLink(h);
    h.hoverLink = a;
    h.hoverLinkBefore = a.style.pointerEvents;
    a.style.pointerEvents = 'auto';
    a.style.cursor = 'pointer';
    const onLeave = () => { if (h.hoverLink === a) disarmLink(h); };
    h.hoverLinkLeave = onLeave;
    a.addEventListener('pointerleave', onLeave, { once: true });
}

function disarmLink(h) {
    if (!h.hoverLink) return;
    if (h.hoverLinkLeave) {
        h.hoverLink.removeEventListener('pointerleave', h.hoverLinkLeave);
        h.hoverLinkLeave = null;
    }
    h.hoverLink.style.pointerEvents = h.hoverLinkBefore || 'none';
    h.hoverLinkBefore = null;
    h.hoverLink = null;
}

function syncHoverLink(h) {
    if (h.page || !h.hoverLink) return;
    if (Number.isFinite(h.hoverClientX) && Number.isFinite(h.hoverClientY)) {
        if (!linkContains(h, h.hoverLink, h.hoverClientX, h.hoverClientY)) disarmLink(h);
    } else if (!h.a11y.contains(h.hoverLink) || isA11yMasked(h, h.hoverLink)) {
        disarmLink(h);
    }
}

// Readies the browser's own menu for a right-click at (x, y), unless Rune's takes it. True when
// the browser's will open.
function armMenu(h, x, y, browser) {
    const document = handleDoc(h);
    disarmMenu(h);
    if (h.secondary === 'primary') { h.secondary = ''; h.menu = 'rune'; return false; }
    const claim = h.secondary === 'app_field'
        ? (browser ? (h.key ? 'field' : 'text') : 'app')
        : (h.secondary === 'app' && browser ? 'text' : h.secondary);
    h.secondary = '';
    if (claim === 'app') { h.menu = 'rune'; return false; }
    h.menu = 'browser';
    if (claim === 'field' && h.key) {
        // The page's field holds the Rune field's text and selection: its menu's Cut, Copy, Paste
        // and Select all edit them, as a page's text field's would.
        h.fieldArmed = true;
        placeField(h.field, [x - 2, y - 2, 4, 4]);
        h.field.style.pointerEvents = 'auto';
        flushLayout(h.field);
        return true;
    }
    if (h.copyText) {
        // The selection, as a page's: in a node under the pointer, selected, so the menu offers
        // Copy and a search for it.
        if (!h.pick) {
            h.pick = document.createElement('div');
            h.pick.setAttribute('data-rune-selection', '');
            const style = document.createElement('style');
            style.textContent = '[data-rune-selection]::selection{background:transparent;color:transparent}';
            canvasStyleRoot(h.canvas)?.append(style);
            h.pickStyle = style;
            canvasRootContainer(h.canvas).append(h.pick);
        }
        h.pick.textContent = h.copyText;
        h.pick.style.cssText = `position:fixed;left:${x - 4}px;top:${y - 4}px;width:8px;height:8px;overflow:hidden;white-space:pre;color:transparent;forced-color-adjust:none;z-index:2;user-select:text;-webkit-user-select:text;`;
        const range = document.createRange();
        range.selectNodeContents(h.pick);
        const selection = selectionOf(h);
        selection.removeAllRanges();
        selection.addRange(range);
        flushLayout(h.pick);
        return true;
    }
    // Flush any deferred mirror update synchronously before hit-testing links/text for the menu.
    if (!h.page) {
        if (h.sendFast) h.sendFast(FAST_A11Y_FLUSH, 0, 0, 0);
        else h.send({ kind: 'a11y_flush' });
    }
    // A link, the text under the pointer, or the page itself (Back, Reload, Print, Inspect).
    const el = linkAt(h, x, y) ?? textAt(h, x, y) ?? h.a11y;
    h.armed = [el, el.style.pointerEvents];
    el.style.pointerEvents = 'auto';
    flushLayout(el);
    return true;
}

function textAt(h, x, y) {
    let hit = null;
    for (const el of h.a11y.querySelectorAll('p, li, h1, h2, h3, h4, h5, h6')) {
        const r = el.getBoundingClientRect();
        if (x >= r.left && x < r.right && y >= r.top && y < r.bottom) hit = el;
    }
    return hit;
}

function disarmMenu(h) {
    if (h.armed) {
        const [el, before] = h.armed;
        el.style.pointerEvents = before;
        h.armed = null;
    }
    if (h.pick?.textContent) {
        const selection = selectionOf(h);
        if (selection.anchorNode && h.pick.contains(selection.anchorNode)) selection.removeAllRanges();
        h.pick.textContent = '';
        h.pick.style.left = '-10000px';
    }
    if (h.fieldArmed) {
        h.fieldArmed = false;
        if (h.caret) placeCaretFields(h);
        else Object.assign(h.field.style, { left: '0px', top: '0px', width: '1px', height: '1px', pointerEvents: 'none' });
    }
    if (h.menu === 'browser') h.menu = '';
    if (h.clickThroughEmpty) updateClickThrough(h, false);
}

function webLink(url) {
    return url.startsWith('https://') || url.startsWith('http://') || url.startsWith('mailto:');
}

function inPlaceSchemeLink(url) {
    return url.startsWith('tel:') || url.startsWith('sms:');
}

// Matches Rust's `open_url::check_href`: allows http:, https:, mailto:, tel:, sms:, or a relative
// path/query/fragment that isn't scheme-relative (`//`).
function safeHref(url) {
    if (typeof url !== 'string') return null;
    const s = url.trim();
    if (!s || s.length > 8192 || /[\s\u0000-\u001f\u007f-\u009f\\"<>^`{|}]/.test(s)) return null;
    if (/%(?![0-9a-fA-F]{2})|%00/.test(s)) return null;
    const delim = s.search(/[:/?#]/);
    if (!s.startsWith('//') && (delim === -1 || s[delim] !== ':')) return s;
    const colon = s.indexOf(':');
    if (colon <= 0) return null;
    const scheme = s.slice(0, colon).toLowerCase();
    const rest = s.slice(colon + 1);
    if (scheme === 'http' || scheme === 'https') {
        if (!rest.startsWith('//')) return null;
        const after = rest.slice(2);
        const end = after.search(/[/?#]/);
        const auth = end === -1 ? after : after.slice(0, end);
        const tail = end === -1 ? '' : after.slice(end);
        if (!auth || /[\[\]]/.test(tail)) return null;
        const at = auth.lastIndexOf('@');
        const hp = at === -1 ? auth : auth.slice(at + 1);
        if (at !== -1 && (!auth.slice(0, at) || /[\[\]@]/.test(auth.slice(0, at)))) return null;
        if (!hp || hp.startsWith('.') || hp.includes('..')) return null;
        return `${scheme}:${rest}`;
    }
    if (scheme === 'mailto') {
        if (!rest || rest.startsWith('//') || /[\[\]]/.test(rest)) return null;
        return `${scheme}:${rest}`;
    }
    if (scheme === 'tel' || scheme === 'sms') {
        if (!rest || rest.startsWith('//') || /[\[\]]/.test(rest)) return null;
        const q = scheme === 'sms' ? rest.indexOf('?') : -1;
        const target = q === -1 ? rest : rest.slice(0, q);
        if (/[*#]|%2[aA3]/.test(target)) return null;
        return `${scheme}:${rest}`;
    }
    return null;
}

const TAGS = { heading: null, button: 'button', link: 'a', image: 'div', progressbar: 'div', text: 'p', scroll_x: 'div', textbox: 'div' };
const RANGE_ROLES = new Set(['slider', 'spinbutton', 'progressbar', 'meter', 'scrollbar']);

function family(name) {
    if (name === 'sans') return 'var(--rune-sans,sans-serif)';
    if (name === 'mono') return 'var(--rune-mono,monospace)';
    const tok = formatFontFamilyToken(name);
    return tok ? `${tok},var(--rune-sans,sans-serif)` : 'var(--rune-sans,sans-serif)';
}

function fontCss(h, item, forceStart = false) {
    const fs = item.s || 14;
    const [fam, weight, lh, tracking, italic, align, textTransform] = item.f;
    const tt = (textTransform === 'uppercase' || textTransform === 'lowercase') ? `text-transform:${textTransform};` : '';
    const ls = (!item.u?.length && item.tw > 0 && (item.k === 'text' || item.k === 'heading'))
        ? calibrateLetterSpacing(h, item.t, fs, item.f, item.tw)
        : tracking;
    return `font:${italic ? 'italic ' : ''}${weight} ${fs}px/${lh}px ${family(fam)};letter-spacing:${ls}px;font-variation-settings:'opsz' ${round1(fs)};text-align:${forceStart ? 'start' : (align || 'start')};${tt}`;
}

// The mirror's first item element, after its stylesheet.
function firstItem(el) {
    let c = el.firstElementChild;
    while (c && c.tagName === 'STYLE') c = c.nextElementSibling;
    return c;
}

function runs(h, el, item) {
    const document = handleDoc(h);
    const calRuns = [];
    const isCtrl = item.k === 'button' || item.k === 'link' || item.k === 'textbox';
    const baseFs = item.s > 0 ? item.s : 14;
    const cb = Array.isArray(item.cb) && item.cb.length === 4 ? item.cb : null;
    let target = el;
    let offX = 0;
    let offY = 0;
    if (cb) {
        offX = round1(cb[0]);
        offY = round1(cb[1]);
        const clip = document.createElement('span');
        clip.style.cssText = `position:absolute;left:${offX}px;top:${offY}px;width:${round1(cb[2])}px;height:${round1(cb[3])}px;overflow:hidden;overflow:clip;pointer-events:none;`;
        el.append(clip);
        target = clip;
    }
    for (const run of item.u) {
        const href = run.h ? safeHref(run.h) : null;
        const pos = Array.isArray(run.r) && run.r.length === 4 ? run.r : null;
        if (pos && isCtrl && run.sb) target.append(document.createTextNode(' '));
        let posBefore = '';
        let posAfter = '';
        let posLs = null;
        let posFs = 0;
        if (pos) {
            posFs = isCtrl && item.s > 0 ? item.s : Math.max(1, round1(pos[3] * 0.85));
            const posLh = isCtrl && item.f ? item.f[2] : round1(pos[3]);
            posBefore = `position:absolute;left:${round1(pos[0] - offX)}px;top:${round1(pos[1] - offY)}px;width:${round1(pos[2])}px;height:${round1(pos[3])}px;font-size:${posFs}px;line-height:${posLh}px;text-align:start;white-space:pre;overflow:visible;`;
            if (pos[2] > 0) {
                posLs = calibrateLetterSpacing(h, run.t, posFs, item.f, pos[2]);
                posBefore += 'letter-spacing:';
                posAfter = `px;font-variation-settings:'opsz' ${round1(posFs)};`;
            }
        }
        const posCss = pos ? (posLs !== null ? `${posBefore}${posLs}${posAfter}` : posBefore) : '';
        const mkTag = run.mk ? 'mark' : 'span';
        const mkCss = run.mk ? 'background:transparent;color:transparent;' : '';
        const appendPlain = () => {
            if (pos) {
                const span = document.createElement(mkTag);
                span.textContent = run.t;
                if (run.lg !== undefined) span.setAttribute('lang', run.lg);
                const tail = run.mk ? mkCss : 'color:transparent;';
                span.style.cssText = `${posCss}${tail}`;
                if (posLs !== null) {
                    calRuns.push({ node: span, text: run.t, fs: posFs, font: item.f, targetW: pos[2], before: posBefore, after: `${posAfter}${tail}`, ls: posLs });
                }
                target.append(span);
            } else if (run.tw > 0 || run.sw > 0) {
                const raw = String(run.t ?? '');
                const sw = run.sw > 0 ? round1(run.sw) : 0;
                let body = raw;
                let trail = '';
                if (sw > 0) {
                    const m = raw.match(/([ \t]+)$/);
                    if (m) {
                        body = raw.slice(0, raw.length - m[1].length);
                        trail = m[1];
                    }
                }
                if (body || !trail) {
                    const span = document.createElement(mkTag);
                    span.textContent = body;
                    if (run.lg !== undefined) span.setAttribute('lang', run.lg);
                    if (run.tw > 0) {
                        const ls = calibrateLetterSpacing(h, body, baseFs, item.f, run.tw);
                        const before = `display:inline;${mkCss}letter-spacing:`;
                        const after = sw > 0 && !trail ? `px;padding-right:${sw}px;` : 'px;';
                        span.style.cssText = `${before}${ls}${after}`;
                        calRuns.push({ node: span, text: body, fs: baseFs, font: item.f, targetW: run.tw, before, after, ls });
                    } else {
                        span.style.cssText = `display:inline;${mkCss}padding-right:${sw}px;`;
                    }
                    target.append(span);
                }
                if (trail) {
                    const pad = document.createElement(mkTag);
                    pad.textContent = trail;
                    pad.style.cssText = `display:inline;${mkCss}padding-right:${sw}px;`;
                    target.append(pad);
                }
            } else if (run.mk || run.lg !== undefined) {
                const span = document.createElement(mkTag);
                span.textContent = run.t;
                if (run.lg !== undefined) span.setAttribute('lang', run.lg);
                if (run.mk) span.style.cssText = mkCss;
                target.append(span);
            } else {
                target.append(document.createTextNode(run.t));
            }
        };
        if (run.h && !href) { appendPlain(); continue; }
        const hasAction = run.p !== undefined && run.i !== undefined;
        if (!href && !hasAction) { appendPlain(); continue; }
        const a = document.createElement('a');
        if (h.preserveHostFocus && !h.page) a.tabIndex = -1;
        if (run.mk) {
            const mk = document.createElement('mark');
            mk.textContent = run.t;
            mk.style.cssText = mkCss;
            a.append(mk);
        } else {
            a.textContent = run.t;
        }
        if (run.d) a.setAttribute('aria-description', run.d);
        if (run.lg !== undefined) a.setAttribute('lang', run.lg);
        const linkTail = `color:transparent;text-decoration:none;pointer-events:${(h.page || h.automation) && !item.dis ? 'auto' : 'none'};`;
        a.style.cssText = `${posCss}${linkTail}`;
        if (pos && posLs !== null) {
            calRuns.push({ node: a, text: run.t, fs: posFs, font: item.f, targetW: pos[2], before: posBefore, after: `${posAfter}${linkTail}`, ls: posLs });
        }
        if (item.dis) {
            a.setAttribute('role', 'link');
            a.setAttribute('aria-disabled', 'true');
        } else if (href && webLink(href)) {
            a.href = href;
            a.target = '_blank';
            a.rel = 'noopener noreferrer';
        } else if (href && inPlaceSchemeLink(href)) {
            a.href = href;
        } else if (href && href !== '#') {
            a.href = href;
            a.addEventListener('click', ev => {
                if (consumeSuppressedClick(h, ev)) return;
                if (ev.defaultPrevented || (ev.button ?? 0) !== 0 || ev.metaKey || ev.ctrlKey || ev.shiftKey || ev.altKey) return;
                ev.preventDefault();
                h.send({ kind: 'a11y_link', path: run.p, link: run.i });
            });
        } else {
            a.href = '#';
            a._opaqueLink = true;
            a.addEventListener('click', ev => {
                if (consumeSuppressedClick(h, ev)) return;
                ev.preventDefault();
                h.send({ kind: 'a11y_link', path: run.p, link: run.i });
            });
        }
        target.append(a);
    }
    el._calRuns = calRuns.length ? calRuns : null;
}

function round1(v) {
    const r = Math.round(v * 10) / 10;
    return r === 0 ? 0 : r;
}

function itemTag(item) {
    return (item.k === 'group' || item.k === 'textbox') ? (item.g || 'div') : item.k === 'heading' ? `h${item.l || 2}` : TAGS[item.k] ?? 'p';
}

function isScrollList(item) {
    return item.k === 'group' && (item.g === 'ul' || item.g === 'ol') && !!item.sc;
}

function itemDomTag(h, item) {
    if (item.k === 'textbox' && h.automation) return item.g || (item.ml ? 'textarea' : 'input');
    if (isScrollList(item)) return 'div';
    return itemTag(item);
}

function itemStyle(h, item, origin) {
    const [x, y, w, bh] = item.r;
    const left = round1(x - origin[0]);
    const top = round1(y - origin[1]);
    const auto = h.automation;
    let css = `position:absolute;left:${left}px;top:${top}px;width:${w}px;height:${bh}px;margin:0;padding:0;border:0;background:transparent;color:transparent;`;
    if (item.k === 'group') {
        // Use `overflow:clip` (with `overflow:hidden` fallback) so browser focus,
        // `scrollIntoViewIfNeeded()`, AT reveal, or `Ctrl+F` cannot create an internal
        // scroll offset independent of Rune's translated content layer.
        const overflow = item.sc ? 'overflow:hidden;overflow:clip;' : 'overflow:visible;';
        const list = item.g === 'ol' || item.g === 'li' ? '' : 'list-style:none;';
        const pe = auto && (item.ti || item.o || item.g === 'li') ? 'pointer-events:auto;' : 'pointer-events:none;';
        return css + overflow + list + pe;
    }
    // A page's horizontal scroller: the browser scrolls it natively, so a flick inside a code
    // block scrolls the block at the compositor's rate while a vertical drag still scrolls the
    // page.
    if (item.k === 'scroll_x') return css + 'overflow-x:auto;overflow-y:hidden;pointer-events:auto;touch-action:pan-x pan-y pinch-zoom;scrollbar-width:none;';
    if (item.k === 'link' || item.k === 'textbox' || item.k === 'button') {
        const fc = item.f ? fontCss(h, item, !!item.u?.length) : 'font:14px/1.25 var(--rune-sans,sans-serif);text-align:start;';
        if (item.k === 'link') return css + (item.dis
            ? `display:block;overflow:hidden;overflow:clip;text-decoration:none;pointer-events:${auto ? 'auto' : 'none'};${fc}`
            : `display:block;overflow:hidden;overflow:clip;text-decoration:none;cursor:pointer;pointer-events:auto;${fc}`);
        if (item.k === 'textbox') {
            return css + (auto
                ? `overflow:hidden;pointer-events:auto;box-sizing:border-box;outline:none;caret-color:transparent;resize:none;appearance:none;-webkit-appearance:none;${fc}-webkit-text-fill-color:transparent;`
                : `overflow:hidden;overflow:clip;pointer-events:none;${fc}`);
        }
        const pe = auto && !item.ca ? 'pointer-events:auto;' : 'pointer-events:none;';
        return css + `overflow:hidden;overflow:clip;${pe}${fc}`;
    }
    if (item.k === 'image' || item.k === 'progressbar') {
        const pe = auto ? 'pointer-events:auto;' : 'pointer-events:none;';
        return css + `overflow:hidden;overflow:clip;${pe}font:14px/1.25 sans-serif;text-align:start;`;
    }
    const fs = item.s || 14;
    if (!item.f) return css + `font:${fs}px/1.25 sans-serif;text-align:start;overflow:hidden;overflow:clip;white-space:pre-wrap;pointer-events:${auto ? 'auto' : 'none'};`;
    css += `${fontCss(h, item)}white-space:pre-wrap;overflow-wrap:break-word;overflow:visible;`;
    if (item.e) return css + 'pointer-events:auto;user-select:text;-webkit-user-select:text;cursor:text;';
    return css + (auto ? 'pointer-events:auto;user-select:none;-webkit-user-select:none;' : 'pointer-events:none;user-select:none;-webkit-user-select:none;');
}

// Wraps an app-mode scroll container's children in a translated content layer so scroll settle
// updates one transform instead of rewriting `style.cssText` on every staying child.
function syncScrollContent(el, sc, listTag = null) {
    const document = ownerDoc(el);
    if (sc) {
        const wantTag = listTag || 'div';
        let wrap = el._scrollContent;
        if (!wrap || wrap.tagName !== wantTag.toUpperCase()) {
            const prev = wrap;
            wrap = document.createElement(wantTag);
            if (!listTag) wrap.setAttribute('role', 'none');
            wrap.setAttribute('data-rune-scroll-content', '');
            const listCss = listTag === 'ul' ? 'margin:0;padding:0;border:0;list-style:none;'
                : listTag === 'ol' ? 'margin:0;padding:0;border:0;' : '';
            wrap.style.cssText = `position:absolute;left:0;top:0;width:0;height:0;overflow:visible;pointer-events:none;${listCss}`;
            const src = prev ?? el;
            while (src.firstElementChild) wrap.insertBefore(src.firstElementChild, null);
            if (prev) { el.insertBefore(wrap, prev); prev.remove(); }
            else el.insertBefore(wrap, null);
            el._scrollContent = wrap;
        }
        const sx = sc[0] ? -sc[0] : 0;
        const sy = sc[1] ? -sc[1] : 0;
        const tr = `translate3d(${sx}px,${sy}px,0)`;
        if (wrap._tr !== tr) {
            wrap._tr = tr;
            wrap.style.transform = tr;
        }
    } else if (el._scrollContent) {
        const wrap = el._scrollContent;
        el._scrollContent = null;
        while (wrap.firstElementChild) el.insertBefore(wrap.firstElementChild, wrap);
        wrap.remove();
    }
}

function needsListSeparatorWrap(parentEl, el) {
    return (parentEl.tagName === 'UL' || parentEl.tagName === 'OL')
        && el.tagName !== 'LI'
        && el.getAttribute('role') === 'separator';
}

function placeA11yChild(h, parentEl, el, cursor, cursors) {
    const document = handleDoc(h);
    let node = el;
    let oldWrap = null;
    if (needsListSeparatorWrap(parentEl, el)) {
        let wrap = el._listWrap;
        if (!wrap) {
            wrap = document.createElement('li');
            wrap.setAttribute('role', 'none');
            wrap.setAttribute('data-rune-list-separator', '');
            wrap.style.cssText = 'display:block;list-style:none;counter-increment:none;margin:0;padding:0;border:0;pointer-events:none;';
            wrap.insertBefore(el, null);
            el._listWrap = wrap;
        } else if (el.parentNode !== wrap && el.parentElement !== wrap) {
            wrap.insertBefore(el, null);
        }
        node = wrap;
    } else if (el._listWrap) {
        oldWrap = el._listWrap;
        el._listWrap = null;
        const wrapParent = oldWrap.parentNode ?? oldWrap.parentElement ?? null;
        if (cursors && wrapParent && cursors.get(wrapParent) === oldWrap) {
            cursors.set(wrapParent, oldWrap.nextElementSibling);
        }
        if (cursor === oldWrap) cursor = oldWrap.nextElementSibling;
    }
    if (cursor && (cursor.parentNode ?? cursor.parentElement ?? null) !== parentEl) {
        cursor = null;
        if (cursors) cursors.set(parentEl, null);
    }
    if (cursor !== node) {
        const oldParent = node.parentNode ?? node.parentElement ?? null;
        if (cursors && oldParent && oldParent !== parentEl && cursors.get(oldParent) === node) {
            cursors.set(oldParent, node.nextElementSibling);
        }
        if (activeElementIn(h) === el || activeElementIn(h) === node) {
            const prevSync = h.syncing;
            h.syncing = true;
            try { parentEl.insertBefore(node, cursor); }
            finally { h.syncing = prevSync; }
        } else {
            parentEl.insertBefore(node, cursor);
        }
    } else {
        cursor = cursor.nextElementSibling;
        if (cursors) cursors.set(parentEl, cursor);
    }
    if (oldWrap) oldWrap.remove();
    return cursor;
}

function removeA11yNode(el) {
    if (el._listWrap) {
        const wrap = el._listWrap;
        el._listWrap = null;
        wrap.remove();
    } else {
        el.remove();
    }
}

function contentParent(el) {
    return el._scrollContent ?? el;
}

function a11yItemKey(tag, item) {
    return item.ca ? `${tag}:${item.p}\x1f${item.ca}` : `${tag}:${item.p}`;
}

function activeMirrorPath(h, activeEl) {
    return (activeEl && activeEl._a11yPath && !activeEl._a11yAction
        && h.a11yByPath.get(activeEl._a11yPath) === activeEl
        && h.a11y.contains(activeEl))
        ? activeEl._a11yPath
        : null;
}

function focusMirrorNode(h, el) {
    if (!el || activeElementIn(h) === el) return;
    if (!el._textboxBound && !el.hasAttribute('tabindex') && !/^(INPUT|TEXTAREA|BUTTON|A|SELECT)$/.test(el.tagName)) return;
    const prevSync = h.syncing;
    h.syncing = true;
    try { el.focus?.({ preventScroll: true }); }
    finally { h.syncing = prevSync; }
}

function dropA11yCalibrated(h, el) {
    if (!el) return;
    h.a11yCalibrated.delete(el);
    delete el._calItem;
    delete el._calRuns;
}

function ensureA11yNode(h, item, tag, key, opts = null) {
    const document = handleDoc(h);
    const cursors = opts?.cursors ?? null;
    const pendingReplace = opts?.pendingReplace ?? null;
    const keepKeys = opts?.keepKeys ?? null;
    let el = h.a11yNodes.get(key);
    let replaced = null;
    if (el && el.tagName !== tag.toUpperCase()) {
        replaced = el;
        if (replaced._path && h.scrollEls.get(replaced._path) === replaced) h.scrollEls.delete(replaced._path);
        if (replaced._a11yPath && h.a11yByPath.get(replaced._a11yPath) === replaced) h.a11yByPath.delete(replaced._a11yPath);
        h.a11yNodes.delete(key);
        el = null;
    } else if (!el && !item.ca && item.p) {
        if (pendingReplace && pendingReplace.has(item.p)) {
            replaced = pendingReplace.get(item.p);
            pendingReplace.delete(item.p);
        } else {
            const prevByPath = h.a11yByPath.get(item.p);
            const prevKey = prevByPath?._a11yKey;
            const canReplace = prevByPath
                && prevByPath.tagName !== tag.toUpperCase()
                && prevKey !== key
                && (keepKeys ? (!prevKey || !keepKeys.has(prevKey)) : (item.k === 'textbox' && !!prevByPath._textboxBound));
            if (canReplace) {
                replaced = prevByPath;
                if (replaced._path && h.scrollEls.get(replaced._path) === replaced) h.scrollEls.delete(replaced._path);
                if (h.a11yByPath.get(item.p) === replaced) h.a11yByPath.delete(item.p);
                if (prevKey && h.a11yNodes.get(prevKey) === replaced) {
                    h.a11yNodes.delete(prevKey);
                    h.a11yMasked.delete(prevKey);
                }
            }
        }
    }
    if (!el) {
        el = document.createElement(tag);
        if (tag === 'button') {
            el.type = 'button';
            el.tabIndex = (h.page && !item.ca) ? 0 : -1;
            el.addEventListener('click', ev => {
                ev.preventDefault();
                if (isA11yMasked(h, el) || consumeForwardedClick(h, el)) return;
                if (el.getAttribute('aria-disabled') === 'true' && (!el._disabledPressable || el._a11yAction)) return;
                if (el._a11yAction) h.send({ kind: 'a11y_custom', path: el._a11yPath, id: el._a11yAction });
                else h.send({ kind: 'a11y_press', path: el._a11yPath });
            });
        } else if (tag === 'a') {
            el._blockLink = true;
            if (h.preserveHostFocus && !h.page) el.tabIndex = -1;
            el.addEventListener('click', ev => {
                if (isA11yMasked(h, el)) { ev.preventDefault(); return; }
                if (consumeSuppressedClick(h, ev)) return;
                if (el.getAttribute('aria-disabled') === 'true') { ev.preventDefault(); return; }
                if (ev.defaultPrevented || (ev.button ?? 0) !== 0 || ev.metaKey || ev.ctrlKey || ev.shiftKey || ev.altKey) return;
                if (el.target === '_blank' || !el._sameTabLink) {
                    if (h.page && el._hashTarget) focusHashTarget(h, el._hashTarget);
                    return;
                }
                ev.preventDefault();
                h.send({ kind: 'a11y_press', path: el._a11yPath });
            });
        }
        h.a11yNodes.set(key, el);
        if (replaced) {
            dropA11yCalibrated(h, replaced);
            const prevSync = h.syncing;
            h.syncing = true;
            try {
                if (item.k === 'group' && replaced._a11yKey === key) {
                    const src = contentParent(replaced);
                    while (src.firstElementChild) el.insertBefore(src.firstElementChild, null);
                }
                const oldSlot = replaced._listWrap ?? replaced;
                if (replaced._listWrap) replaced._listWrap = null;
                const parent = oldSlot.parentNode ?? oldSlot.parentElement ?? null;
                if (parent) {
                    if (typeof parent.replaceChild === 'function') parent.replaceChild(el, oldSlot);
                    else { parent.insertBefore(el, oldSlot); oldSlot.remove(); }
                    if (cursors && cursors.get(parent) === oldSlot) cursors.set(parent, el);
                } else {
                    oldSlot.remove();
                }
            } finally {
                h.syncing = prevSync;
            }
        }
    }
    if (item.k === 'textbox' && !el._textboxBound) {
        el._textboxBound = true;
        if (h.automation && (tag === 'input' || tag === 'textarea')) {
            el._autoTextbox = true;
            ensureA11yFormStyle(h);
            el._secure = false;
            el._mirrorValue = '';
            el.tabIndex = h.preserveHostFocus ? -1 : 0;
            if (tag === 'textarea') el.wrap = 'off';
            el.addEventListener('focus', ev => {
                if (el.getAttribute('aria-disabled') === 'true' || h.disposed || h.syncing) return;
                if (h.preserveHostFocus) rememberHostFocus(h, ev?.relatedTarget);
                if (h.key === el._a11yPath) return;
                if (h.forwardedClick && h.forwardedClick.active && h.forwardedClick.target === el) return;
                h.send({ kind: 'a11y_press', path: el._a11yPath });
            });
            el.addEventListener('blur', ev => {
                if (h.disposed || h.syncing) return;
                if (!ownsFocusTarget(h, blurTarget(h, ev, el))) h.clearMods?.();
                if (h.key !== el._a11yPath) return;
                if (ev?.relatedTarget?.hasAttribute?.('data-rune-clipboard')) return;
                if (ev?.relatedTarget?._autoTextbox || ev?.relatedTarget === h.canvas) return;
                h.send({ kind: 'field_blur', key: el._a11yPath });
            });
            el.addEventListener('click', ev => {
                if (consumeForwardedClick(h, el)) return;
                if (el.getAttribute('aria-disabled') === 'true' || h.disposed || h.syncing) { ev.preventDefault(); return; }
                if (h.key !== el._a11yPath) h.send({ kind: 'a11y_press', path: el._a11yPath });
            });
            el.addEventListener('input', ev => {
                if (h.disposed || h.syncing) return;
                if (el.getAttribute('aria-disabled') === 'true' || el.readOnly) {
                    const prev = h.syncing;
                    h.syncing = true;
                    try { el.value = el._secure ? '' : (el._mirrorValue ?? ''); }
                    finally { h.syncing = prev; }
                    return;
                }
                if (el._secure) {
                    const kind = secureKind(ev, el);
                    const text = el.value;
                    el.value = '';
                    if (kind === 'secure_replace') {
                        h.send({ kind: 'a11y_value', path: el._a11yPath, text });
                    } else if (text) {
                        if (h.key !== el._a11yPath) h.send({ kind: 'a11y_press', path: el._a11yPath });
                        h.send({ kind: 'secure', key: el._a11yPath, text });
                    }
                    return;
                }
                const text = el.value;
                el._mirrorValue = text;
                h.send({ kind: 'a11y_value', path: el._a11yPath, text });
            });
            el.addEventListener('keydown', ev => {
                if (h.disposed || h.syncing || ev.isComposing || ev.keyCode === 229) return;
                if (el.getAttribute('aria-disabled') === 'true') return;
                h.shift = ev.shiftKey;
                const chord = (ev.metaKey || ev.ctrlKey) && !ev.getModifierState?.('AltGraph');
                const nav = FIELD_NAV_KEYS;
                const sendBackDel = el._secure && (ev.key === 'Backspace' || ev.key === 'Delete');
                const atBoundaryDel = !el._secure && (
                    (ev.key === 'Backspace' && el.selectionStart === 0 && el.selectionEnd === 0) ||
                    (ev.key === 'Delete' && el.selectionStart === el.value.length && el.selectionEnd === el.value.length)
                );
                if (!chord && !sendBackDel && !atBoundaryDel && !nav.includes(ev.key)) return;
                if (!el._secure && ((chord && ['a', 'c', 'x', 'z', 'y'].includes(ev.key.toLowerCase())) || isPasteKeyChord(ev))) return;
                if (h.key !== el._a11yPath) h.send({ kind: 'a11y_press', path: el._a11yPath });
                const browser = browserShortcut(ev, true);
                const deferTabPrevent = h.preserveHostFocus && ev.key === 'Tab' && !ev.ctrlKey && !ev.metaKey && !ev.altKey;
                const deferMacCtrl = isMacFieldControlChord(ev, true);
                if (!browser && !deferTabPrevent && !deferMacCtrl) ev.preventDefault();
                h.keyUsed = false;
                h.tabExiting = false;
                h.send({ kind: 'key', key: ev.key, code: ev.code ?? '', shift: !!ev.shiftKey,
                    ctrl: !!ev.ctrlKey, alt: !!ev.altKey, meta: !!ev.metaKey, repeat: !!ev.repeat });
                const used = h.keyUsed;
                const tabExited = h.tabExiting;
                h.keyUsed = false;
                h.tabExiting = false;
                if (deferTabPrevent) {
                    if (used) {
                        ev.preventDefault();
                    } else if (tabExited) {
                        if (activeElementIn(h) !== h.canvas) handOffCanvasTabExit(h, el);
                        else suspendBridgeSubtreesForTabExit(h);
                        return;
                    } else {
                        ev.preventDefault();
                    }
                }
                if (deferMacCtrl && used) ev.preventDefault();
                if (h.preserveHostFocus && !used && ev.key === 'Escape' && !ev.ctrlKey && !ev.metaKey && !ev.altKey) {
                    h.keyUsed = false;
                    if (h.key) h.send({ kind: 'field_blur', key: h.key, escape: true });
                    const redirected = h.keyUsed;
                    h.keyUsed = false;
                    if (redirected) ev.preventDefault();
                    else releaseHostFocus(h, el);
                    return;
                }
                if (browser && shouldPreventKeydown(ev, true, used, h.copyText)) ev.preventDefault();
            });
        } else {
            el.tabIndex = h.page ? 0 : -1;
            el._textboxTabIndex = true;
            const focusField = () => {
                if (el.getAttribute('aria-disabled') === 'true' || h.disposed || h.syncing) return;
                h.send({ kind: 'a11y_press', path: el._a11yPath });
            };
            el._textboxClick = ev => {
                ev.preventDefault();
                focusField();
            };
            el._textboxFocus = () => {
                focusField();
            };
            el.addEventListener('click', el._textboxClick);
            el.addEventListener('focus', el._textboxFocus);
        }
    } else if (item.k !== 'textbox' && el._textboxBound && !el._autoTextbox) {
        if (el._textboxClick) el.removeEventListener('click', el._textboxClick);
        if (el._textboxFocus) el.removeEventListener('focus', el._textboxFocus);
        delete el._textboxClick;
        delete el._textboxFocus;
        el._textboxBound = false;
        if (el._textboxTabIndex) {
            delete el._textboxTabIndex;
            el.tabIndex = -1;
            removeAttrIfPresent(el, 'tabindex');
        }
    }
    el._a11yKey = key;
    el._a11yPath = item.p;
    el._a11yAction = item.ca || '';
    if (!item.ca) h.a11yByPath.set(item.p, el);
    return el;
}

// `position:absolute` blockifies each positioned run span, so browsers insert a space between
// adjacent positioned runs when computing a control's accessible name from contents. Detect
// adjacent runs meeting with no separator or ASCII whitespace (mid-word, hyphen, or CJK wraps)
// so `applyA11yItem` can set `aria-label` while keeping the positioned spans for find-in-page.
function hasJoinedPositionedRuns(list) {
    if (!Array.isArray(list) || list.length < 2) return false;
    for (let i = 1; i < list.length; i++) {
        const prev = list[i - 1];
        const cur = list[i];
        if (cur.sb) continue;
        const prevPos = Array.isArray(prev.r) && prev.r.length === 4;
        const curPos = Array.isArray(cur.r) && cur.r.length === 4;
        if (!prevPos && !curPos) continue;
        const pt = String(prev.t ?? '');
        const ct = String(cur.t ?? '');
        if (!pt || !ct) continue;
        if (!/[ \t\r\n\f]$/.test(pt) && !/^[ \t\r\n\f]/.test(ct)) return true;
    }
    return false;
}

function applyA11yItem(h, el, item, tag, origin) {
    // Writing `cssText` invalidates the node's style and its layout: only do it when the
    // mirror's item actually moved or changed.
    const css = itemStyle(h, item, origin);
    if (el._css !== css) { el._css = css; el.style.cssText = css; }
    const container = item.k === 'group' || item.k === 'scroll_x';
    const noContent = container || item.k === 'image' || item.k === 'progressbar' || !!el._autoTextbox;
    if (noContent && el._sig !== undefined) {
        delete el._sig;
        delete el._calRuns;
        el.replaceChildren();
        el.textContent = '';
    }
    const listTag = isScrollList(item) ? item.g : null;
    syncScrollContent(el, item.k === 'group' ? item.sc : null, listTag);
    const semEl = listTag ? el._scrollContent : el;
    const semTag = listTag || tag;
    if (item.i) { semEl.id = item.i; delete semEl._autoFocusId; } else if (semEl._autoFocusId && h.focusMirrorEl === semEl) { semEl.id = semEl._autoFocusId; } else { delete semEl._autoFocusId; semEl.removeAttribute('id'); }
    if (listTag && el.getAttribute('id') !== null) el.removeAttribute('id');
    if (semTag === 'main' || item.o === 'main') {
        if (item.i) {
            el._mainTabIndex = true;
            el.tabIndex = -1;
            setAttrIfChanged(el, 'tabindex', '-1');
        } else {
            delete el._mainTabIndex;
            if (el.getAttribute('tabindex') === '-1') el.removeAttribute('tabindex');
        }
    } else if (el._mainTabIndex) {
        delete el._mainTabIndex;
        if (item.k !== 'textbox' && el.getAttribute('tabindex') === '-1') el.removeAttribute('tabindex');
    }
    if (item.ti) {
        if (el.getAttribute(h.testIdAttr) !== item.ti) el.setAttribute(h.testIdAttr, item.ti);
    } else if (el.getAttribute(h.testIdAttr) !== null) {
        el.removeAttribute(h.testIdAttr);
    }
    if (semTag === 'ol' && item.st !== undefined) {
        const v = String(item.st);
        if (semEl.getAttribute('start') !== v) semEl.setAttribute('start', v);
    } else if (semEl.getAttribute('start') !== null) {
        semEl.removeAttribute('start');
    }
    // `El::description` and `El::described_by`'s words: what a reader says after the name.
    if (item.d) semEl.setAttribute('aria-description', item.d); else semEl.removeAttribute('aria-description');
    // Role-carrying containers, live text (`status`, `alert`, `log`), images and progressbars.
    if (listTag) {
        setAttrIfChanged(el, 'role', 'none');
        if (item.o === undefined) removeAttrIfPresent(semEl, 'role');
        else setAttrIfChanged(semEl, 'role', item.o);
    } else if (item.k === 'image') {
        if (el.getAttribute('role') !== 'img') el.setAttribute('role', 'img');
    } else if (tag !== 'button') {
        const role = item.o ?? (item.k === 'progressbar' ? 'progressbar' : null);
        if (role === null) {
            if (el.getAttribute('role') !== null) el.removeAttribute('role');
        } else if (el.getAttribute('role') !== role) {
            el.setAttribute('role', role);
        }
    }
    if (item.lv === undefined) {
        if (semEl.getAttribute('aria-live') !== null) semEl.removeAttribute('aria-live');
    } else if (semEl.getAttribute('aria-live') !== item.lv) {
        semEl.setAttribute('aria-live', item.lv);
    }
    const rangeAttrs = [
        ['aria-valuemin', item.rg ? String(item.rg[0]) : undefined],
        ['aria-valuemax', item.rg ? String(item.rg[1]) : undefined],
        ['aria-valuenow', item.rg ? String(item.rg[2]) : undefined],
        ['aria-valuetext', item.vt],
        ['aria-multiselectable', item.ms ? 'true' : undefined],
        ['aria-required', item.rq ? 'true' : undefined],
        ['aria-multiline', item.ml ? 'true' : undefined],
        ['aria-readonly', item.ro ? 'true' : undefined],
        ['aria-invalid', item.inv ? 'true' : undefined],
        ['aria-modal', item.mo ? 'true' : undefined],
        ['aria-sort', item.so || undefined],
        ['aria-roledescription', item.rd],
        ['aria-placeholder', item.ph],
        ['aria-keyshortcuts', item.ks || undefined],
        ['aria-haspopup', item.hp],
        ['aria-orientation', item.or],
        ['aria-autocomplete', item.ac],
        ['aria-current', item.cu],
        ['aria-controls', item.ct],
        ['aria-owns', item.ow],
        ['aria-rowcount', item.rc !== undefined ? String(item.rc) : undefined],
        ['aria-colcount', item.cc !== undefined ? String(item.cc) : undefined],
        ['aria-rowindex', item.ri !== undefined ? String(item.ri) : undefined],
        ['aria-colindex', item.ci !== undefined ? String(item.ci) : undefined],
        ['aria-rowspan', item.rs !== undefined ? String(item.rs) : undefined],
        ['aria-colspan', item.cs !== undefined ? String(item.cs) : undefined],
        ['aria-posinset', item.n ? String(item.n[0]) : undefined],
        ['aria-setsize', item.n ? String(item.n[1] ?? -1) : undefined],
        ['aria-selected', item.se === undefined ? undefined : String(item.se)],
        ['aria-checked', item.c || undefined],
        ['aria-pressed', item.pr || undefined],
    ];
    for (const [name, value] of rangeAttrs) {
        if (value === undefined) {
            if (semEl.getAttribute(name) !== null) semEl.removeAttribute(name);
        } else if (semEl.getAttribute(name) !== value) {
            semEl.setAttribute(name, value);
        }
    }
    if (item.dis) {
        if (semEl.getAttribute('aria-disabled') !== 'true') semEl.setAttribute('aria-disabled', 'true');
    } else if (semEl.getAttribute('aria-disabled') !== null) {
        semEl.removeAttribute('aria-disabled');
    }
    if (item.b) {
        if (semEl.getAttribute('aria-busy') !== 'true') semEl.setAttribute('aria-busy', 'true');
    } else if (semEl.getAttribute('aria-busy') !== null) {
        semEl.removeAttribute('aria-busy');
    }
    if (item.dir) {
        if (semEl.getAttribute('dir') !== item.dir) semEl.setAttribute('dir', item.dir);
    } else if (item.k !== 'scroll_x' && semEl.getAttribute('dir') !== null) {
        semEl.removeAttribute('dir');
    }
    if (item.lg !== undefined) {
        if (semEl.getAttribute('lang') !== item.lg) semEl.setAttribute('lang', item.lg);
    } else if (semEl.getAttribute('lang') !== null) {
        semEl.removeAttribute('lang');
    }
    if (item.x === true || item.x === false) {
        const v = String(item.x);
        if (semEl.getAttribute('aria-expanded') !== v) semEl.setAttribute('aria-expanded', v);
    } else if (semEl.getAttribute('aria-expanded') !== null) {
        semEl.removeAttribute('aria-expanded');
    }
    if (item.k !== 'heading') {
        if (item.l) {
            const v = String(item.l);
            if (semEl.getAttribute('aria-level') !== v) semEl.setAttribute('aria-level', v);
        } else if (semEl.getAttribute('aria-level') !== null) {
            semEl.removeAttribute('aria-level');
        }
    }
    if (tag === 'button') {
        el._disabledPressable = !!item.dp;
        if (item.ca) {
            el.tabIndex = -1;
            if (el.getAttribute('data-rune-a11y-action') !== item.ca) el.setAttribute('data-rune-a11y-action', item.ca);
        } else if (el.getAttribute('data-rune-a11y-action') !== null) {
            el.removeAttribute('data-rune-a11y-action');
        }
        // A control's role (a palette's option, a tab, a switch, a toggle button, a range control).
        if (item.o === undefined) removeAttrIfPresent(el, 'role');
        else setAttrIfChanged(el, 'role', item.o);
    }
    const combobox = item.k === 'button' && item.o === 'combobox';
    const textbox = item.k === 'textbox';
    const rangeControl = item.k === 'button' && (item.o === 'slider' || item.o === 'spinbutton' || item.o === 'scrollbar');
    const isCtrlLink = item.k === 'button' || item.k === 'link';
    const labelOnly = !!item.lo && isCtrlLink;
    const joinedRunsLabel = !labelOnly && isCtrlLink && !combobox && !rangeControl && hasJoinedPositionedRuns(item.u);
    const ariaLabel = item.t
        ? (joinedRunsLabel ? item.t.replace(/[ \t\r\n\f]+/g, ' ').trim() : item.t)
        : '';
    if (item.k === 'group' || item.k === 'image' || item.k === 'progressbar' || combobox || textbox || rangeControl || ((labelOnly || joinedRunsLabel) && item.k === 'button')) {
        if (ariaLabel) {
            if (semEl.getAttribute('aria-label') !== ariaLabel) semEl.setAttribute('aria-label', ariaLabel);
        } else if (semEl.getAttribute('aria-label') !== null) {
            semEl.removeAttribute('aria-label');
        }
    } else if (item.k === 'button') {
        if (el.getAttribute('aria-label') !== null) el.removeAttribute('aria-label');
    } else if (item.k === 'link') {
        if ((labelOnly || joinedRunsLabel) && ariaLabel) {
            if (el.getAttribute('aria-label') !== ariaLabel) el.setAttribute('aria-label', ariaLabel);
        } else if (el.getAttribute('aria-label') !== null) {
            el.removeAttribute('aria-label');
        }
        const href = item.dis ? null : safeHref(item.h);
        if (href) {
            el.href = href;
            el._hashTarget = href.startsWith('#') && href.length > 1 ? href.slice(1) : '';
            el._sameTabLink = !webLink(href) && !inPlaceSchemeLink(href) && (!h.page || !href.startsWith('#'));
            if (el.getAttribute('role') === 'link') el.removeAttribute('role');
            if (!h.page && webLink(href)) { el.target = '_blank'; el.rel = 'noopener noreferrer'; }
            else { el.removeAttribute('target'); el.removeAttribute('rel'); }
        } else {
            el._hashTarget = '';
            el._sameTabLink = false;
            el.removeAttribute('href');
            el.removeAttribute('target');
            el.removeAttribute('rel');
            if (item.dis && el.getAttribute('role') !== 'link') el.setAttribute('role', 'link');
        }
    }
    if (item.k === 'scroll_x') {
        if (el.getAttribute('data-rune-scroll-x') === null) el.setAttribute('data-rune-scroll-x', '');
        if (!el._scrollXBound) {
            el._scrollXBound = true;
            // The browser scrolls this container itself; Rune draws the content where the
            // container says it is.
            el.addEventListener('scroll', () => {
                const path = el._path;
                if (path && !h.disposed) h.send({ kind: 'scroll_x', path, x: readScrollX(el) });
            }, { passive: true });
        }
        if (el._path !== item.p) { el._path = item.p; h.scrollEls.set(item.p, el); }
    } else {
        if (el.getAttribute('data-rune-scroll-x') !== null) el.removeAttribute('data-rune-scroll-x');
        if (el._path && h.scrollEls.get(el._path) === el) { h.scrollEls.delete(el._path); el._path = undefined; }
    }

    if (el._autoTextbox) {
        el._secure = !!item.sec;
        if (el.tagName === 'INPUT') {
            const wantType = item.sec ? 'password' : item.o === 'searchbox' ? 'search' : 'text';
            if (el.type !== wantType) el.type = wantType;
        }
        el.readOnly = !!item.ro;
        const autoPh = item.ph ?? item.iph;
        if (autoPh) {
            if (el.getAttribute('placeholder') !== autoPh) el.setAttribute('placeholder', autoPh);
        } else if (el.getAttribute('placeholder') !== null) {
            el.removeAttribute('placeholder');
        }
        const nextVal = item.sec ? '' : (item.v ?? '');
        el._mirrorValue = nextVal;
        if (el.value !== nextVal) {
            const prevSync = h.syncing;
            h.syncing = true;
            try { el.value = nextVal; }
            finally { h.syncing = prevSync; }
        }
    }
    const content = labelOnly ? '' : (combobox || textbox) ? (item.v ?? '') : rangeControl ? '' : (item.t ?? '');
    const sig = noContent ? '' : item.u?.length ? `${item.dis ? '1' : '0'}:${item.s ?? ''}:${item.f ? item.f.join(',') : ''}:${item.cb ? item.cb.join(',') : ''}:${JSON.stringify(item.u)}` : content;
    if (!noContent && el._sig !== sig) {
        el._sig = sig;
        if (item.u?.length) {
            el.replaceChildren();
            runs(h, el, item);
        } else {
            delete el._calRuns;
            if (el.firstElementChild) el.replaceChildren();
            el.textContent = content;
        }
    }
    const hasCal = !noContent && ((!item.u?.length && item.tw > 0 && (item.k === 'text' || item.k === 'heading')) || !!el._calRuns?.length);
    if (hasCal) {
        el._calItem = { item, origin };
        h.a11yCalibrated.add(el);
    } else if (el._calItem) {
        delete el._calItem;
        h.a11yCalibrated.delete(el);
    }
    return container;
}

function setFieldLabel(h, field, explicitLabel, fallbackLabel) {
    const usesFallback = !explicitLabel;
    setAttrIfChanged(field, 'aria-label', usesFallback ? fallbackLabel : explicitLabel);
    if (field === h.textarea) h.textareaUsesFallback = usesFallback;
    else if (field === h.input) h.inputUsesFallback = usesFallback;
    else if (field === h.password) h.passwordUsesFallback = usesFallback;
}

function applyFieldLabelDefaults(h, fl) {
    if (!Array.isArray(fl) || fl.length < 2) return;
    const nextText = typeof fl[0] === 'string' && fl[0] ? fl[0] : DEFAULT_TEXT_INPUT_LABEL;
    const nextPassword = typeof fl[1] === 'string' && fl[1] ? fl[1] : DEFAULT_PASSWORD_INPUT_LABEL;
    if (nextText !== h.textInputLabel) {
        h.textInputLabel = nextText;
        if (h.textareaUsesFallback) h.textarea.setAttribute('aria-label', nextText);
        if (h.inputUsesFallback) h.input.setAttribute('aria-label', nextText);
    }
    if (nextPassword !== h.passwordInputLabel) {
        h.passwordInputLabel = nextPassword;
        if (h.passwordUsesFallback) h.password.setAttribute('aria-label', nextPassword);
    }
}

function isA11yMasked(h, el) {
    for (let cur = el; cur && cur !== h.a11y; cur = cur.parentElement) {
        if (cur._modalMasked) return true;
    }
    return false;
}

function setA11yNodeMasked(el, masked) {
    if (!el) return;
    if (masked) {
        if (!el._modalMasked) {
            el._modalPrevInert = !!el.inert;
            el._modalPrevAriaHidden = el.getAttribute('aria-hidden');
            el._modalMasked = true;
        }
        if (!el.inert) el.inert = true;
        setAttrIfChanged(el, 'aria-hidden', 'true');
    } else if (el._modalMasked) {
        const prevInert = !!el._modalPrevInert;
        const prevAriaHidden = el._modalPrevAriaHidden;
        delete el._modalMasked;
        delete el._modalPrevInert;
        delete el._modalPrevAriaHidden;
        if (el.inert !== prevInert) el.inert = prevInert;
        if (prevAriaHidden === null || prevAriaHidden === undefined) removeAttrIfPresent(el, 'aria-hidden');
        else setAttrIfChanged(el, 'aria-hidden', prevAriaHidden);
    }
}

function syncA11yMasked(h, keys) {
    const next = keys.length ? new Set(keys) : null;
    for (const key of h.a11yMasked) {
        if (!next || !next.has(key)) {
            setA11yNodeMasked(h.a11yNodes.get(key), false);
            h.a11yMasked.delete(key);
        }
    }
    if (next) {
        for (const key of next) {
            const el = h.a11yNodes.get(key);
            if (!el) continue;
            setA11yNodeMasked(el, true);
            h.a11yMasked.add(key);
        }
    }
}

function syncA11yPatch(h, patch) {
    if (Array.isArray(patch.fl)) applyFieldLabelDefaults(h, patch.fl);
    if (patch.dir !== undefined) {
        if (patch.dir) {
            if (h.a11y.getAttribute('dir') !== patch.dir) h.a11y.setAttribute('dir', patch.dir);
        } else if (h.a11y.getAttribute('dir') !== null) {
            h.a11y.removeAttribute('dir');
        }
    }
    if (patch.lang !== undefined) {
        if (patch.lang) {
            if (h.a11y.getAttribute('lang') !== patch.lang) h.a11y.setAttribute('lang', patch.lang);
        } else if (h.a11y.getAttribute('lang') !== null) {
            h.a11y.removeAttribute('lang');
        }
        syncDocumentLang(h, patch.lang);
    }
    const activeEl = activeElementIn(h);
    const prevActivePath = activeMirrorPath(h, activeEl);
    let upsertPaths = null;
    if (patch.d?.length && patch.u?.length) {
        upsertPaths = new Set();
        for (const item of patch.u) {
            if (!item.ca && item.p) upsertPaths.add(item.p);
        }
    }
    let pendingReplace = null;
    if (patch.d) {
        const prevSync = h.syncing;
        const suppressBlur = Boolean(prevActivePath && upsertPaths?.has(prevActivePath));
        for (const key of patch.d) {
            const el = h.a11yNodes.get(key);
            if (!el) continue;
            const path = el._a11yPath;
            const isReplaced = Boolean(upsertPaths && path && !el._a11yAction && upsertPaths.has(path) && !pendingReplace?.has(path));
            if (el._path && h.scrollEls.get(el._path) === el) h.scrollEls.delete(el._path);
            if (path && h.a11yByPath.get(path) === el) h.a11yByPath.delete(path);
            h.a11yNodes.delete(key);
            h.a11yMasked.delete(key);
            dropA11yCalibrated(h, el);
            if (isReplaced) {
                if (!pendingReplace) pendingReplace = new Map();
                pendingReplace.set(path, el);
            } else if (suppressBlur && (el === activeEl || el.contains?.(activeEl))) {
                h.syncing = true;
                try { removeA11yNode(el); }
                finally { h.syncing = prevSync; }
            } else {
                removeA11yNode(el);
            }
        }
    }
    if (patch.u) {
        const ensureOpts = { pendingReplace };
        for (const item of patch.u) {
            const keyTag = itemTag(item);
            const domTag = itemDomTag(h, item);
            const key = a11yItemKey(keyTag, item);
            const el = ensureA11yNode(h, item, domTag, key, ensureOpts);
            applyA11yItem(h, el, item, domTag, [0, 0]);
        }
    }
    if (pendingReplace) {
        for (const oldEl of pendingReplace.values()) removeA11yNode(oldEl);
    }
    if (patch.o) {
        for (const [parentKey, childKeys] of Object.entries(patch.o)) {
            const host = parentKey === '' ? h.a11y : h.a11yNodes.get(parentKey);
            if (!host) continue;
            const container = parentKey === '' ? h.a11y : contentParent(host);
            let cursor = parentKey === '' ? firstItem(container) : container.firstElementChild;
            for (const childKey of childKeys) {
                const childEl = h.a11yNodes.get(childKey);
                if (!childEl) continue;
                cursor = placeA11yChild(h, container, childEl, cursor, null);
            }
        }
    }
    if (Array.isArray(patch.m)) {
        syncA11yMasked(h, patch.m);
    } else if (h.a11yMasked.size) {
        for (const key of h.a11yMasked) {
            const el = h.a11yNodes.get(key);
            if (el && !el._modalMasked) setA11yNodeMasked(el, true);
        }
    }
    if (prevActivePath) focusMirrorNode(h, h.a11yByPath.get(prevActivePath));
    syncHoverLink(h);
    syncAutoTextboxHandoff(h);
    resyncMirrorFocus(h);
}

function syncAutoTextboxHandoff(h) {
    const mirrorField = activeAutoTextbox(h);
    if (!mirrorField) return;
    const active = activeElementIn(h);
    const onHidden = active === h.textarea || active === h.input || active === h.password;
    parkHiddenFields(h);
    applyInputSemantics(
        mirrorField,
        h.inputMode,
        h.autofill,
        h.field === h.password || !!mirrorField._secure,
        h.enterKeyHint,
        h.autocapitalize,
        h.autocorrect,
    );
    if (onHidden) {
        const prev = h.syncing;
        h.syncing = true;
        try { mirrorField.focus({ preventScroll: true }); }
        finally { h.syncing = prev; }
    }
}

function markA11yFlushed(h) {
    if (h.a11yFlushed) return;
    h.a11yFlushed = true;
    if (h.staticReady && !h.swapped) dropStatic(h);
}

// Holds `[data-rune-static]` in place after `runepresent` until the first `syncA11y` flush (or
// until released with `hold = false`), so split-chunk mirror builds never leave a gap with neither
// the static export nor the live mirror in the accessibility tree.
export function holdStaticForA11y(h, hold) {
    if (h.disposed) return;
    h.holdStaticForA11y = !!hold;
    if (!h.holdStaticForA11y && h.staticReady && !h.swapped) dropStatic(h);
}

export function syncA11y(h, json) {
    if (h.disposed) return;
    const payload = JSON.parse(json);
    if (payload && !Array.isArray(payload) && payload.p === 1) {
        syncA11yPatch(h, payload);
        markA11yFlushed(h);
        return;
    }
    const items = payload;
    const seen = new Set();
    const els = [];
    const cursors = new Map([[h.a11y, firstItem(h.a11y)]]);
    const prevActivePath = activeMirrorPath(h, activeElementIn(h));
    const keepKeys = new Set();
    for (const item of items) keepKeys.add(a11yItemKey(itemTag(item), item));
    const ensureOpts = { cursors, keepKeys };
    for (const item of items) {
        const keyTag = itemTag(item);
        const domTag = itemDomTag(h, item);
        const key = a11yItemKey(keyTag, item);
        seen.add(key);
        const el = ensureA11yNode(h, item, domTag, key, ensureOpts);
        const parent = item.a === undefined ? null : items[item.a];
        const parentHost = item.a === undefined ? h.a11y : els[item.a];
        const parentEl = item.a === undefined ? h.a11y : contentParent(parentHost);
        const container = applyA11yItem(h, el, item, domTag, parent ? parent.r : [0, 0]);
        els.push(el);
        if (container) {
            const target = contentParent(el);
            if (!cursors.has(target)) cursors.set(target, target.firstElementChild);
        }
        placeA11yChild(h, parentEl, el, cursors.get(parentEl) ?? null, cursors);
    }
    for (const [key, el] of h.a11yNodes) {
        if (!seen.has(key)) {
            if (el._path && h.scrollEls.get(el._path) === el) h.scrollEls.delete(el._path);
            if (el._a11yPath && h.a11yByPath.get(el._a11yPath) === el) h.a11yByPath.delete(el._a11yPath);
            removeA11yNode(el);
            h.a11yNodes.delete(key);
            h.a11yMasked.delete(key);
            dropA11yCalibrated(h, el);
        }
    }
    if (h.a11yMasked.size) syncA11yMasked(h, []);
    if (prevActivePath) focusMirrorNode(h, h.a11yByPath.get(prevActivePath));
    syncHoverLink(h);
    syncAutoTextboxHandoff(h);
    resyncMirrorFocus(h);
    markA11yFlushed(h);
}

// An app's focus (`Runtime::web_a11y_focus`), for a reader: the browser's own focus stays on the
// canvas (where keys go) or its text field, so the canvas is an `application` whose active
// descendant is a proxy in its fallback content saying the focused element's role, name and
// states. Two proxies, taking turns, so every move is a change of active descendant a reader
// follows, even between two elements alike. A text field's name goes on the field the browser
// edits.
function textPointAt(root, offset) {
    let rem = Math.max(0, offset | 0);
    let last = null;
    const walk = node => {
        if (node.nodeType === 3) {
            const len = (node.nodeValue ?? '').length;
            last = { node, offset: len };
            if (rem <= len) return { node, offset: rem };
            rem -= len;
            return null;
        }
        const kids = node.childNodes;
        if (kids) {
            for (let i = 0; i < kids.length; i++) {
                const hit = walk(kids[i]);
                if (hit) return hit;
            }
        }
        return null;
    };
    return walk(root) ?? last ?? { node: root, offset: 0 };
}

function syncMirrorSelection(h, sel) {
    const document = handleDoc(h);
    if (h.key || !hasSelectionApi(h)) return;
    const anchorEl = h.a11yByPath.get(sel.ap);
    const focusEl = h.a11yByPath.get(sel.fp);
    if (!anchorEl || !focusEl) return;
    const selection = selectionOf(h);
    if (!selection) return;
    const a = textPointAt(anchorEl, sel.a);
    const f = textPointAt(focusEl, sel.f);
    if (typeof selection.setBaseAndExtent === 'function') {
        selection.setBaseAndExtent(a.node, a.offset, f.node, f.offset);
        h.mirrorSel = true;
    } else if (typeof document.createRange === 'function') {
        const range = document.createRange();
        range.setStart(a.node, a.offset);
        range.setEnd(f.node, f.offset);
        selection.removeAllRanges();
        selection.addRange(range);
        h.mirrorSel = true;
    }
}

function clearMirrorSelection(h) {
    if (!h.mirrorSel || h.key || !hasSelectionApi(h)) {
        h.mirrorSel = false;
        return;
    }
    const selection = selectionOf(h);
    if (selection?.anchorNode && h.a11y.contains(selection.anchorNode)) {
        selection.removeAllRanges();
    }
    h.mirrorSel = false;
}

const FOCUS_CELL_ROLES = new Set(['gridcell', 'cell', 'columnheader', 'rowheader']);
const FOCUS_REQUIRED_CONTAINER = Object.freeze({
    listitem: 'list',
    option: 'listbox',
    treeitem: 'tree',
    tab: 'tablist',
    menuitem: 'menu',
    menuitemcheckbox: 'menu',
    menuitemradio: 'menu',
    row: 'grid',
    gridcell: 'grid',
    cell: 'table',
    columnheader: 'grid',
    rowheader: 'grid',
});

const FOCUS_PROXY_HIDDEN_STYLE = 'position:absolute;left:0;top:0;width:0;height:0;margin:0;padding:0;border:0;overflow:hidden;pointer-events:none;';

function clearFocusProxy(el) {
    for (const a of [...el.attributes]) {
        if (a.name === 'role' || a.name.startsWith('aria-') || a.name === 'data-rune-selection') {
            el.removeAttribute(a.name);
        }
    }
    el.setAttribute('aria-hidden', 'true');
    el.style.cssText = FOCUS_PROXY_HIDDEN_STYLE;
    el.textContent = '';
}

function setFocusProxyRect(el, rect) {
    const [rawX, rawY, rawW, rawH] = Array.isArray(rect) && rect.length >= 4 ? rect : [0, 0, 0, 0];
    const x = Number.isFinite(rawX) ? round1(rawX) : 0;
    const y = Number.isFinite(rawY) ? round1(rawY) : 0;
    const w = Number.isFinite(rawW) && rawW > 0 ? round1(rawW) : 0;
    const bh = Number.isFinite(rawH) && rawH > 0 ? round1(rawH) : 0;
    el.style.cssText = `position:absolute;left:${x}px;top:${y}px;width:${w}px;height:${bh}px;margin:0;padding:0;border:0;overflow:hidden;pointer-events:none;color:transparent;`;
}

function ownsTokens(el) {
    const raw = el?.getAttribute('aria-owns') ?? '';
    return raw.trim() ? raw.trim().split(/\s+/) : [];
}

function setOwnsToken(el, token, present) {
    if (!el || !token) return;
    const tokens = ownsTokens(el);
    const idx = tokens.indexOf(token);
    if (present) {
        if (idx >= 0) return;
        tokens.push(token);
    } else {
        if (idx < 0) return;
        tokens.splice(idx, 1);
    }
    if (tokens.length > 0) el.setAttribute('aria-owns', tokens.join(' '));
    else el.removeAttribute('aria-owns');
}

function syncFocusOwnership(h, owner) {
    const id = h.focusContainer?.id;
    if (!id) return;
    for (const target of [h.canvas, h.textarea, h.input]) {
        if (target !== owner) setOwnsToken(target, id, false);
    }
    if (owner) setOwnsToken(owner, id, true);
}

function isVisibleInA11yMirror(h, el) {
    if (!el || !h.a11y || el === h.a11y) return false;
    let cur = el;
    while (cur && cur !== h.a11y) {
        if (cur.getAttribute?.('aria-hidden') === 'true' || cur.hasAttribute?.('inert')) return false;
        cur = cur.parentNode ?? cur.parentElement ?? null;
    }
    return cur === h.a11y;
}

function mirrorSemanticEl(el) {
    if (!el) return null;
    const wrap = el._scrollContent;
    // Only scrolling ul/ol lists move their role, id, and label onto `_scrollContent`;
    // other scroll containers keep semantics on `el` and wrap children in `role="none"`.
    return wrap && wrap.getAttribute('role') !== 'none' ? wrap : el;
}

function resolveMirrorFocusTarget(h, f, fieldOwns) {
    if (fieldOwns || !f || typeof f.p !== 'string' || !f.p || f.sec || f.sel || f.o === 'textbox') {
        return null;
    }
    const raw = h.a11yByPath.get(f.p);
    if (!raw || raw._a11yAction) return null;
    const target = mirrorSemanticEl(raw);
    return isVisibleInA11yMirror(h, target) ? target : null;
}

function setMirrorFocusOwnership(h, active) {
    if (!h.a11y) return;
    if (active) {
        if (!h.a11y.id) h.a11y.id = `rune-a11y-${h.instanceId}`;
        setOwnsToken(h.canvas, h.a11y.id, true);
    } else if (h.a11y.id) {
        setOwnsToken(h.canvas, h.a11y.id, false);
    }
}

function clearMirrorFocusTarget(h) {
    const prev = h.focusMirrorEl;
    if (prev) {
        h.focusMirrorEl = null;
        if (prev._autoFocusId && prev.id === prev._autoFocusId) {
            prev.removeAttribute('id');
        }
        delete prev._autoFocusId;
    }
    setMirrorFocusOwnership(h, false);
}

function patchMirrorFocusRect(h, el, rect) {
    if (!el || el.parentNode !== h.a11y || !Array.isArray(rect) || rect.length < 4) return;
    const [rawX, rawY, rawW, rawH] = rect;
    if (!Number.isFinite(rawX) || !Number.isFinite(rawY) || !Number.isFinite(rawW) || !Number.isFinite(rawH)) return;
    el.style.left = `${round1(rawX)}px`;
    el.style.top = `${round1(rawY)}px`;
    el.style.width = `${rawW > 0 ? round1(rawW) : 0}px`;
    el.style.height = `${rawH > 0 ? round1(rawH) : 0}px`;
    el._css = '';
}

function resyncMirrorFocus(h) {
    if (!h.focusActive || !h.focusLastJson || !h.focusLastPath || h.focusOwner !== h.canvas) return;
    const current = h.focusMirrorEl;
    const mapped = h.a11yByPath.get(h.focusLastPath);
    if (current) {
        const stillSame = mirrorSemanticEl(mapped) === current;
        if (!stillSame || !isVisibleInA11yMirror(h, current)) {
            focusA11y(h, h.focusLastJson);
        } else if (current.id && h.canvas.getAttribute('aria-activedescendant') !== current.id) {
            h.canvas.setAttribute('aria-activedescendant', current.id);
        }
    } else if (mapped) {
        focusA11y(h, h.focusLastJson);
    }
}

function focusSemanticSignature(f) {
    if (!f || typeof f !== 'object') return '';
    const keys = Object.keys(f).filter(k => k !== 'r').sort();
    const copy = {};
    for (const k of keys) copy[k] = f[k];
    return JSON.stringify(copy);
}

function resetFocusWrapper(el) {
    if (!el) return;
    for (const a of [...el.attributes]) {
        if (a.name.startsWith('aria-')) el.removeAttribute(a.name);
    }
    el.setAttribute('role', 'none');
}

function syncFocusWrappers(h, f) {
    resetFocusWrapper(h.focusContainer);
    resetFocusWrapper(h.focusRow);
    if (!f) return;
    const isCell = FOCUS_CELL_ROLES.has(f.o);
    const containerRole = f.co || FOCUS_REQUIRED_CONTAINER[f.o] || null;
    if (containerRole) {
        h.focusContainer.setAttribute('role', containerRole);
        if (f.cl) h.focusContainer.setAttribute('aria-label', f.cl);
        if (f.cms) h.focusContainer.setAttribute('aria-multiselectable', 'true');
        if (f.cor) h.focusContainer.setAttribute('aria-orientation', f.cor);
        if (f.crc !== undefined) h.focusContainer.setAttribute('aria-rowcount', String(f.crc));
        if (f.ccc !== undefined) h.focusContainer.setAttribute('aria-colcount', String(f.ccc));
    }
    if (isCell) {
        h.focusRow.setAttribute('role', 'row');
        const rowIndex = f.rri ?? f.ri;
        if (rowIndex !== undefined) h.focusRow.setAttribute('aria-rowindex', String(rowIndex));
    }
}

function syncFieldA11y(h, field, f, defaultLabel, { label = f?.t || '', ac = f?.ac || undefined, testId = f?.ti || undefined } = {}) {
    field._a11yOwnerKey = f ? (h.key || '') : '';
    setFieldLabel(h, field, label, defaultLabel);
    const attrs = [
        ['aria-description', f?.d || undefined],
        ['aria-roledescription', f?.rd || undefined],
        ['aria-disabled', f?.dis ? 'true' : undefined],
        ['aria-busy', f?.b ? 'true' : undefined],
        ['aria-readonly', f?.ro ? 'true' : undefined],
        ['aria-invalid', f?.inv ? 'true' : undefined],
        ['aria-required', f?.rq ? 'true' : undefined],
        ['aria-placeholder', f?.ph || undefined],
        ['aria-haspopup', f?.hp || undefined],
        ['aria-autocomplete', ac],
        ['aria-current', f?.cu || undefined],
        ['aria-controls', f?.ct || undefined],
        ['aria-keyshortcuts', f?.ks || undefined],
        ['aria-multiline', field.tagName === 'TEXTAREA' && f ? (f.ml ? 'true' : 'false') : undefined],
        [h.testIdAttr, testId],
    ];
    for (const [name, value] of attrs) {
        if (value === undefined) removeAttrIfPresent(field, name);
        else setAttrIfChanged(field, name, value);
    }
    // Preserve any live `h.focusContainer.id` token owned via `syncFocusOwnership` while replacing
    // the field's own `f.ow` relation tokens (already resolved by `focus.rs`).
    const focusCid = h.focusContainer?.id || '';
    const hadFocusCid = Boolean(focusCid) && ownsTokens(field).includes(focusCid);
    const nextOwns = f?.ow ? String(f.ow).trim().split(/\s+/).filter(Boolean) : [];
    if (hadFocusCid && !nextOwns.includes(focusCid)) nextOwns.push(focusCid);
    if (nextOwns.length > 0) setAttrIfChanged(field, 'aria-owns', nextOwns.join(' '));
    else removeAttrIfPresent(field, 'aria-owns');
}

export function focusA11y(h, json) {
    const document = handleDoc(h);
    if (h.disposed || h.page) return;
    const f = json ? JSON.parse(json) : null;
    if (f && Array.isArray(f.fl)) applyFieldLabelDefaults(h, f.fl);
    if (!h.focusProxies) {
        const container = document.createElement('div');
        container.id = `rune-focus-container-${h.instanceId}`;
        container.setAttribute('data-rune-focus-container', '');
        container.setAttribute('role', 'none');
        const embeddedOverlay = Boolean(h.embedded && canvasParentContainer(h.canvas));
        container.style.cssText = embeddedOverlay
            ? 'position:absolute;inset:0;overflow:hidden;overflow:clip;pointer-events:none;z-index:1;color:transparent;forced-color-adjust:none;'
            : 'position:fixed;inset:0;overflow:hidden;overflow:clip;pointer-events:none;z-index:1;color:transparent;forced-color-adjust:none;';
        if (h.keyboardShiftY > 0) {
            container.style.transform = `translate3d(0, ${-h.keyboardShiftY}px, 0)`;
        }
        const row = document.createElement('div');
        row.setAttribute('data-rune-focus-row', '');
        row.setAttribute('role', 'none');
        row.style.cssText = 'position:absolute;inset:0;margin:0;padding:0;border:0;pointer-events:none;';
        container.append(row);
        const a11yParent = h.a11y?.parentNode ?? h.a11y?.parentElement ?? null;
        if (embeddedOverlay) {
            if (a11yParent) a11yParent.insertBefore(container, h.a11y);
            else h.canvas.after(container);
        } else {
            (a11yParent ?? document.body).append(container);
        }
        h.focusContainer = container;
        h.focusRow = row;
        if (embeddedOverlay) syncEmbeddedMirrorBox(h);
        h.focusProxies = [0, 1].map(n => {
            const el = document.createElement('div');
            el.id = `rune-focus-${h.instanceId}-${n}`;
            el.tabIndex = -1;
            el.setAttribute('aria-hidden', 'true');
            el.style.cssText = FOCUS_PROXY_HIDDEN_STYLE;
            row.append(el);
            return el;
        });
        h.focusTurn = 0;
        h.focusActive = false;
        h.focusSemSig = '';
        h.focusOwner = null;
        h.focusFieldKey = '';
        if (!h.canvas.hasAttribute('role')) {
            h.canvas.setAttribute('role', 'application');
            h.addedRole = true;
        }
        if (document.title && !h.canvas.hasAttribute('aria-label')) {
            h.canvas.setAttribute('aria-label', document.title);
            h.addedAriaLabel = true;
        }
    }
    const activeText = h.field === h.input ? h.input : h.textarea;
    if (!f) {
        h.canvas.removeAttribute('aria-activedescendant');
        h.textarea.removeAttribute('aria-activedescendant');
        h.input.removeAttribute('aria-activedescendant');
        syncFocusOwnership(h, null);
        clearMirrorFocusTarget(h);
        h.focusActive = false;
        h.focusSemSig = '';
        h.focusOwner = null;
        h.focusFieldKey = '';
        h.focusLastJson = null;
        h.focusLastPath = '';
        syncFocusWrappers(h, null);
        for (const p of h.focusProxies) clearFocusProxy(p);
        syncFieldA11y(h, h.textarea, null, h.textInputLabel);
        syncFieldA11y(h, h.input, null, h.textInputLabel);
        syncFieldA11y(h, h.password, null, h.passwordInputLabel);
        clearMirrorSelection(h);
        return;
    }
    if (f.o === 'textbox' && !f.te && f.f === undefined) {
        // The bridge's real <textarea>, <input>, or <input type="password"> is the sole active control
        // (or the mirror <input>/<textarea> itself in automation mode): clear the canvas focus proxies
        // so no duplicate textbox node appears in the tree.
        h.canvas.removeAttribute('aria-activedescendant');
        h.textarea.removeAttribute('aria-activedescendant');
        h.input.removeAttribute('aria-activedescendant');
        syncFocusOwnership(h, null);
        clearMirrorFocusTarget(h);
        h.focusActive = false;
        h.focusSemSig = '';
        h.focusOwner = null;
        h.focusFieldKey = '';
        h.focusLastJson = null;
        h.focusLastPath = '';
        syncFocusWrappers(h, null);
        for (const p of h.focusProxies) clearFocusProxy(p);
        if (h.automation && activeAutoTextbox(h)) {
            syncFieldA11y(h, h.textarea, null, h.textInputLabel);
            syncFieldA11y(h, h.input, null, h.textInputLabel);
            syncFieldA11y(h, h.password, null, h.passwordInputLabel);
        } else if (f.sec) {
            syncFieldA11y(h, h.password, f, h.passwordInputLabel);
            syncFieldA11y(h, h.textarea, null, h.textInputLabel);
            syncFieldA11y(h, h.input, null, h.textInputLabel);
        } else {
            syncFieldA11y(h, activeText, f, h.textInputLabel);
            syncFieldA11y(h, activeText === h.input ? h.textarea : h.input, null, h.textInputLabel);
            syncFieldA11y(h, h.password, null, h.passwordInputLabel);
        }
        clearMirrorSelection(h);
        return;
    }
    // Only editable text hosts holding DOM focus (`f.te === true`) own the focus proxy via
    // `activeText`; named non-editable containers (trees/grids/listboxes with `f.f`) stay on canvas.
    const fieldOwns = Boolean(f.te);
    const owner = fieldOwns ? activeText : h.canvas;
    const focusFieldKey = fieldOwns ? (h.key || '') : '';
    const nextSemSig = focusSemanticSignature(f);
    const mirrorEl = resolveMirrorFocusTarget(h, f, fieldOwns);
    h.focusLastJson = json;
    h.focusLastPath = !fieldOwns && typeof f.p === 'string' ? f.p : '';
    if (h.focusActive && h.focusSemSig === nextSemSig && h.focusOwner === owner && h.focusFieldKey === focusFieldKey && h.focusMirrorEl === mirrorEl) {
        // Geometry-only movement (scroll, zoom, resize, live_offset): reposition the active target
        // in place without flipping focusTurn or rewriting aria-activedescendant so AT does not
        // re-announce the same focused control.
        if (mirrorEl) patchMirrorFocusRect(h, mirrorEl, f.r);
        else setFocusProxyRect(h.focusProxies[h.focusTurn], f.r);
        return;
    }
    const inactiveText = activeText === h.input ? h.textarea : h.input;
    const taAc = (f.fac ?? (f.o === 'combobox' ? f.ac : undefined)) || undefined;
    const sameFieldOwner = fieldOwns
        && f.f !== undefined
        && Boolean(h.key)
        && activeText._a11yOwnerKey === h.key;
    syncFieldA11y(h, h.password, null, h.passwordInputLabel);
    syncFieldA11y(h, inactiveText, null, h.textInputLabel);
    if (sameFieldOwner) {
        // Active-descendant payloads (`focus.rs`) carry only limited owner metadata (`f`, `fac`,
        // `fti`), so keep the focused textbox's `aria-required`, `aria-invalid`, and description
        // attributes while updating supplied overrides and clearing `aria-keyshortcuts`.
        removeAttrIfPresent(activeText, 'aria-keyshortcuts');
        setFieldLabel(h, activeText, f.f || '', h.textInputLabel);
        if (taAc === undefined) removeAttrIfPresent(activeText, 'aria-autocomplete');
        else setAttrIfChanged(activeText, 'aria-autocomplete', taAc);
        if (f.fti) setAttrIfChanged(activeText, h.testIdAttr, f.fti);
        else removeAttrIfPresent(activeText, h.testIdAttr);
    } else {
        syncFieldA11y(h, activeText, null, h.textInputLabel, {
            label: fieldOwns && f.f ? f.f : '',
            ac: taAc,
            testId: f.fti || undefined,
        });
    }
    if (mirrorEl) {
        if (h.focusMirrorEl && h.focusMirrorEl !== mirrorEl) clearMirrorFocusTarget(h);
        syncFocusWrappers(h, null);
        for (const p of h.focusProxies) clearFocusProxy(p);
        if (!mirrorEl.id) {
            const autoId = `rune-a11y-node-${h.instanceId}-${++h.a11yAutoId}`;
            mirrorEl.id = autoId;
            mirrorEl._autoFocusId = autoId;
        }
        patchMirrorFocusRect(h, mirrorEl, f.r);
        clearMirrorSelection(h);
        inactiveText.removeAttribute('aria-activedescendant');
        activeText.removeAttribute('aria-activedescendant');
        syncFocusOwnership(h, null);
        setMirrorFocusOwnership(h, true);
        h.canvas.setAttribute('aria-activedescendant', mirrorEl.id);
        h.focusMirrorEl = mirrorEl;
        h.focusActive = true;
        h.focusSemSig = nextSemSig;
        h.focusOwner = owner;
        h.focusFieldKey = focusFieldKey;
        return;
    }
    clearMirrorFocusTarget(h);
    syncFocusWrappers(h, f);
    clearFocusProxy(h.focusProxies[h.focusTurn]);
    h.focusTurn ^= 1;
    const el = h.focusProxies[h.focusTurn];
    clearFocusProxy(el);
    el.removeAttribute('aria-hidden');
    setFocusProxyRect(el, f.r);
    el.setAttribute('role', f.o);
    el.setAttribute('aria-label', f.t ?? '');
    if (f.d) el.setAttribute('aria-description', f.d);
    if (f.rd) el.setAttribute('aria-roledescription', f.rd);
    if (f.c) el.setAttribute('aria-checked', f.c);
    if (f.pr) el.setAttribute('aria-pressed', f.pr);
    if (f.s !== undefined) el.setAttribute('aria-selected', String(f.s));
    if (f.x !== undefined) el.setAttribute('aria-expanded', String(f.x));
    if (f.n) { el.setAttribute('aria-posinset', String(f.n[0])); el.setAttribute('aria-setsize', String(f.n[1] ?? -1)); }
    if (f.l) el.setAttribute('aria-level', String(f.l));
    if (f.dis) el.setAttribute('aria-disabled', 'true');
    if (f.b) el.setAttribute('aria-busy', 'true');
    if (f.ms) el.setAttribute('aria-multiselectable', 'true');
    if (f.rq) el.setAttribute('aria-required', 'true');
    if (f.ml) el.setAttribute('aria-multiline', 'true');
    if (f.inv) el.setAttribute('aria-invalid', 'true');
    if (f.mo) el.setAttribute('aria-modal', 'true');
    if (f.so) el.setAttribute('aria-sort', f.so);
    if (f.ph) el.setAttribute('aria-placeholder', f.ph);
    if (f.ks) el.setAttribute('aria-keyshortcuts', f.ks);
    if (f.hp) el.setAttribute('aria-haspopup', f.hp);
    if (f.or) el.setAttribute('aria-orientation', f.or);
    if (f.ac) el.setAttribute('aria-autocomplete', f.ac);
    if (f.cu) el.setAttribute('aria-current', f.cu);
    if (f.ct) el.setAttribute('aria-controls', f.ct);
    if (f.ow) el.setAttribute('aria-owns', f.ow);
    if (f.rc !== undefined) el.setAttribute('aria-rowcount', String(f.rc));
    if (f.cc !== undefined) el.setAttribute('aria-colcount', String(f.cc));
    if (f.ri !== undefined) el.setAttribute('aria-rowindex', String(f.ri));
    if (f.ci !== undefined) el.setAttribute('aria-colindex', String(f.ci));
    if (f.rs !== undefined) el.setAttribute('aria-rowspan', String(f.rs));
    if (f.cs !== undefined) el.setAttribute('aria-colspan', String(f.cs));
    if (f.ro) el.setAttribute('aria-readonly', 'true');
    if (f.sel) {
        el.setAttribute('data-rune-selection', JSON.stringify(f.sel));
        syncMirrorSelection(h, f.sel);
    } else {
        clearMirrorSelection(h);
    }
    if (f.rg) {
        el.setAttribute('aria-valuemin', String(f.rg[0]));
        el.setAttribute('aria-valuemax', String(f.rg[1]));
        el.setAttribute('aria-valuenow', String(f.rg[2]));
    }
    if (f.vt) {
        el.setAttribute('aria-valuetext', f.vt);
    } else if (f.v) {
        if (RANGE_ROLES.has(f.o)) el.setAttribute('aria-valuetext', f.v);
        else el.textContent = f.v;
    }
    inactiveText.removeAttribute('aria-activedescendant');
    syncFocusOwnership(h, owner);
    if (fieldOwns) {
        // Typing in a field whose highlighted row this is (combobox/palette): only the owning text
        // field exposes aria-activedescendant so WAI-ARIA 1.2 single-owner aria-owns stays valid.
        h.canvas.removeAttribute('aria-activedescendant');
        activeText.setAttribute('aria-activedescendant', el.id);
    } else {
        activeText.removeAttribute('aria-activedescendant');
        h.canvas.setAttribute('aria-activedescendant', el.id);
    }
    h.focusActive = true;
    h.focusSemSig = nextSemSig;
    h.focusOwner = owner;
    h.focusFieldKey = focusFieldKey;
}

const LIVE_REGION_STYLE = 'position:absolute;width:1px;height:1px;margin:-1px;overflow:hidden;clip-path:inset(50%);white-space:nowrap;';

function attachLiveRegion(el, a11y) {
    if (!a11y || el.parentNode || el.parentElement) return;
    const parent = a11y.parentNode ?? a11y.parentElement;
    if (typeof parent?.insertBefore === 'function') parent.insertBefore(el, a11y);
}

function createLiveRegion(kind, a11y) {
    const el = ownerDoc(a11y).createElement('div');
    el.setAttribute('aria-live', kind);
    el.setAttribute('aria-atomic', 'true');
    el.setAttribute('aria-relevant', 'additions text');
    el.setAttribute('role', kind === 'assertive' ? 'alert' : 'status');
    el.style.cssText = LIVE_REGION_STYLE;
    el._livePending = [];
    el._liveScheduled = false;
    el._liveRaf = 0;
    el._liveSeq = 0;
    attachLiveRegion(el, a11y);
    return el;
}

// `Tx::announce`: two live regions (polite and assertive) pre-mounted inside `mount()` so screen
// readers observe the very first announcement. Same-frame calls in the same lane queue and join
// on a single next-frame flush instead of clobbering earlier messages, while emptying the region
// before the frame lets identical consecutive announcements re-announce.
export function announceA11y(h, text, assertive) {
    if (h.disposed) return;
    // Strip trailing U+200B (appended by Rust's Announcement::words on alternating repeats)
    // before blank-checking and joining so "Saved.\u200B" + "Copied" yields "Saved. Copied".
    const trimmed = typeof text === 'string' ? text.replace(/[\s\u200B]+$/, '').trim() : '';
    if (!trimmed) return;
    h.live ??= {};
    const kind = assertive ? 'assertive' : 'polite';
    let el = h.live[kind];
    if (!el) {
        el = createLiveRegion(kind, h.a11y);
        h.live[kind] = el;
    } else {
        attachLiveRegion(el, h.a11y);
    }
    const pending = (el._livePending ??= []);
    pending.push(trimmed);
    if (el._liveScheduled) return;
    el._liveScheduled = true;
    const seq = (el._liveSeq = (el._liveSeq || 0) + 1);
    el.textContent = '';
    const liveRafHost = rafHostOf(handleWin(h));
    el._liveRaf = liveRafHost.requestAnimationFrame(() => {
        el._liveScheduled = false;
        el._liveRaf = 0;
        if (h.disposed || el._liveSeq !== seq) return;
        const items = el._livePending?.splice(0) ?? [];
        if (items.length === 0) return;
        el.textContent = items.length === 1
            ? items[0]
            : items.map((s, i) => (i + 1 < items.length ? s.replace(/\.+$/, '') : s)).filter(Boolean).join('. ');
    });
}

const writeTelemetryOut = (tel, out) => {
    if (!out || out.length < 10) return;
    if (!tel) {
        out[0] = Number.NaN;
        return;
    }
    for (let i = 0; i < 10; i++) out[i] = tel[i];
};

// Pops the oldest matching PointerEvent.timeStamp (ms since timeOrigin) for touch pointer `id`
// (optionally filtered by phase code: 0=any, 1=down, 2=move, 3=up, 4=cancel), clamped to
// performance.now(), or NaN when absent, non-finite, or non-positive.
export function takeTouchTimestamp(h, id, phase = TOUCH_PHASE_ANY) {
    return takeTouchTelemetry(h, id, null, phase);
}

// Pops the matching captured touch sample for `id` and `phase` (0=any, 1=down, 2=move, 3=up,
// 4=cancel), writing its 10-lane W3C Pointer Events Level 3 telemetry vector into `out` (when
// provided) and returning the clamped timestamp (or NaN). Enforces strict contact lifecycle
// boundaries per `pointerId`: `down` and `move` never cross another phase for `id`, and `up` /
// `cancel` never cross a `down` or opposite terminal boundary (so a missed/evicted `up` can never
// steal a subsequent contact's samples when `pointerId` is reused), draining only stale `move`
// samples belonging to the same contact.
export function takeTouchTelemetry(h, id, out, phase = TOUCH_PHASE_ANY) {
    const wantId = normalizePointerId(id);
    const len = h.touchLen;
    const ring = h.touchRing;
    const head = h.touchHead;
    const wantPhase = typeof phase === 'number' ? phase : TOUCH_PHASE_ANY;
    const isTerminal = wantPhase === TOUCH_PHASE_UP || wantPhase === TOUCH_PHASE_CANCEL;
    let match = -1;
    for (let k = 0; k < len; k++) {
        const base = ((head + k) & TOUCH_RING_MASK) * TOUCH_SAMPLE_STRIDE;
        if (ring[base + 10] !== wantId) continue;
        const entryPhase = ring[base + 12];
        if (wantPhase === TOUCH_PHASE_ANY || entryPhase === wantPhase) {
            match = k;
            break;
        }
        // Terminal lookup may skip only `move` samples of the current contact; any `down` or
        // opposite terminal marks a contact boundary and stops the search.
        if (isTerminal) {
            if (entryPhase !== TOUCH_PHASE_MOVE) break;
            continue;
        }
        // `down` and `move` must match the contact's leading entry for `id`.
        break;
    }
    if (match < 0) {
        if (isTerminal && len > 0) {
            // Drain only leading stale `move` samples for `id` before any contact boundary.
            let write = 0;
            let stopDrain = false;
            for (let read = 0; read < len; read++) {
                const src = ((head + read) & TOUCH_RING_MASK) * TOUCH_SAMPLE_STRIDE;
                const sameId = ring[src + 10] === wantId;
                const entryPhase = ring[src + 12];
                if (sameId && !stopDrain) {
                    if (entryPhase === TOUCH_PHASE_MOVE) continue;
                    stopDrain = true;
                }
                if (write !== read) {
                    const dst = ((head + write) & TOUCH_RING_MASK) * TOUCH_SAMPLE_STRIDE;
                    ring.copyWithin(dst, src, src + TOUCH_SAMPLE_STRIDE);
                }
                write++;
            }
            h.touchLen = write;
        }
        writeTelemetryOut(null, out);
        return Number.NaN;
    }
    const matchBase = ((head + match) & TOUCH_RING_MASK) * TOUCH_SAMPLE_STRIDE;
    if (out && out.length >= 10) {
        for (let i = 0; i < 10; i++) out[i] = ring[matchBase + i];
    }
    const ts = ring[matchBase + 11];
    if (match === 0) {
        h.touchHead = (head + 1) & TOUCH_RING_MASK;
        h.touchLen = len - 1;
    } else if (isTerminal) {
        let write = 0;
        for (let read = 0; read < len; read++) {
            const src = ((head + read) & TOUCH_RING_MASK) * TOUCH_SAMPLE_STRIDE;
            const drop = read === match
                || (read < match && ring[src + 10] === wantId && ring[src + 12] === TOUCH_PHASE_MOVE);
            if (drop) continue;
            if (write !== read) {
                const dst = ((head + write) & TOUCH_RING_MASK) * TOUCH_SAMPLE_STRIDE;
                ring.copyWithin(dst, src, src + TOUCH_SAMPLE_STRIDE);
            }
            write++;
        }
        h.touchLen = write;
    } else {
        for (let k = match; k + 1 < len; k++) {
            const dst = ((head + k) & TOUCH_RING_MASK) * TOUCH_SAMPLE_STRIDE;
            const src = ((head + k + 1) & TOUCH_RING_MASK) * TOUCH_SAMPLE_STRIDE;
            ring.copyWithin(dst, src, src + TOUCH_SAMPLE_STRIDE);
        }
        h.touchLen = len - 1;
    }
    if (!Number.isFinite(ts) || ts <= 0) return Number.NaN;
    const now = performance.now();
    return Number.isFinite(now) && now > 0 ? Math.min(ts, now) : ts;
}

// Pops the oldest queued Safari/WebKit trackpad GestureEvent sample into `out`
// (`[phase, scaleDelta, rotDeltaCcw, xCss, yCss, cancelled]`).
export function takeWebGesture(h, out) {
    const queue = h?.gestureQueue;
    if (!queue || queue.length === 0) {
        if (out && out.length >= 6) out[0] = Number.NaN;
        return false;
    }
    const item = queue.shift();
    if (out && out.length >= 6) {
        for (let i = 0; i < 6; i++) out[i] = item[i];
    }
    return true;
}

// Whether a Safari/WebKit trackpad GestureEvent is actively forwarding phases to Rust.
export function isWebGestureActive(h) {
    return h?.gesture?.kind === 'forwarding';
}

// Reads the latest captured 10-lane W3C Pointer Events Level 3 telemetry vector for non-touch
// (`mouse` / `pen`) input into `out`. For `isMove`, drains coalesced `pointermove` samples in FIFO
// order and falls back to `lastPointerTelemetry`. Returns `true` when telemetry was written.
export function takePointerTelemetry(h, isMove, out) {
    const tel = isMove && h.pointerMoveTelemetry.length > 0
        ? h.pointerMoveTelemetry.shift()
        : h.lastPointerTelemetry;
    writeTelemetryOut(tel, out);
    return tel !== null;
}

export function performanceNow() {
    return performance.now();
}

// Cancels any pending touch-hold confirmation frames or trailing macrotask.
function ensureTouchHandles(h) {
    const document = handleDoc(h);
    if (h.touchHandles) return h.touchHandles;
    const root = document.createElement('div');
    root.setAttribute('data-rune-touch-handles', '');
    root.setAttribute('aria-hidden', 'true');
    root.style.cssText = 'position:fixed;inset:0;pointer-events:none;z-index:2147483646;user-select:none;-webkit-user-select:none;display:none';
    const state = { root, drag: null, start: null, end: null };
    const makeHandle = which => {
        const el = document.createElement('div');
        el.setAttribute('data-rune-touch-handle', which);
        el.style.cssText = 'position:fixed;left:0;top:0;width:44px;height:44px;pointer-events:auto;touch-action:none;cursor:grab;box-sizing:border-box;display:none';
        const stem = document.createElement('div');
        stem.style.cssText = 'position:absolute;left:21px;width:2px;background:var(--rune-selection-handle,#2563eb);border-radius:1px;pointer-events:none';
        const dot = document.createElement('div');
        dot.style.cssText = 'position:absolute;left:16px;top:16px;width:12px;height:12px;border-radius:50%;background:var(--rune-selection-handle,#2563eb);box-shadow:0 1px 3px rgba(0,0,0,0.28);pointer-events:none';
        el.append(stem, dot);
        const anchor = { x: 0, top: 0, bottom: 0 };
        el.addEventListener('pointerdown', event => {
            if (h.disposed) return;
            if (event.pointerType !== 'touch') {
                cancelTouchHandleDrag(h, false);
                syncTouchHandles(h, false, 0, 0, 0, false, 0, 0, 0, false);
                forwardPointerToCanvas(h, 'pointerdown', event);
                return;
            }
            event.preventDefault();
            event.stopPropagation();
            try { el.setPointerCapture(event.pointerId); } catch {}
            const box = h.canvas.getBoundingClientRect();
            const wx = event.clientX - box.left;
            const wy = event.clientY - box.top;
            const midY = (anchor.top + anchor.bottom) * 0.5;
            const offsetY = Number.isFinite(midY) ? midY - wy : 0;
            state.drag = { pointerId: event.pointerId, which, offsetY };
            h.send({ kind: 'touch_handle_grab', handle: which, x: wx, y: wy + offsetY });
        });
        el.addEventListener('pointermove', event => {
            const drag = state.drag;
            if (!drag || drag.pointerId !== event.pointerId || drag.which !== which || h.disposed) return;
            event.preventDefault();
            event.stopPropagation();
            const box = h.canvas.getBoundingClientRect();
            const dx = event.clientX - box.left;
            const dy = (event.clientY - box.top) + drag.offsetY;
            if (h.sendFast) h.sendFast(FAST_TOUCH_HANDLE_DRAG, 0, dx, dy);
            else h.send({ kind: 'touch_handle_drag', x: dx, y: dy });
        });
        const finish = (event, cancelled) => {
            const drag = state.drag;
            if (!drag || drag.pointerId !== event.pointerId || drag.which !== which) return;
            state.drag = null;
            event.preventDefault();
            event.stopPropagation();
            try { if (el.hasPointerCapture?.(event.pointerId)) el.releasePointerCapture(event.pointerId); } catch {}
            if (!h.disposed) h.send({ kind: 'touch_handle_release', cancelled });
        };
        el.addEventListener('pointerup', event => finish(event, false));
        el.addEventListener('pointercancel', event => finish(event, true));
        el.addEventListener('lostpointercapture', event => finish(event, true));
        root.append(el);
        return { el, stem, anchor };
    };
    state.start = makeHandle('start');
    state.end = makeHandle('end');
    document.body.append(root);
    h.touchHandles = state;
    return state;
}

function cancelTouchHandleDrag(h, deferSend) {
    const ui = h.touchHandles;
    const drag = ui?.drag;
    if (!drag) return;
    ui.drag = null;
    const handleEl = drag.which === 'start' ? ui.start?.el : ui.end?.el;
    try { if (handleEl?.hasPointerCapture?.(drag.pointerId)) handleEl.releasePointerCapture(drag.pointerId); } catch {}
    if (h.disposed) return;
    if (deferSend) {
        queueMicrotask(() => {
            if (!h.disposed) h.send({ kind: 'touch_handle_release', cancelled: true });
        });
    } else {
        h.send({ kind: 'touch_handle_release', cancelled: true });
    }
}

export function syncTouchHandles(h, visible, sx, sy0, sy1, sVis, ex, ey0, ey1, eVis) {
    if (!visible || (!sVis && !eVis)) {
        if (h.touchHandles) {
            cancelTouchHandleDrag(h, true);
            h.touchHandles.root.style.display = 'none';
            h.touchHandles.start.el.style.display = 'none';
            h.touchHandles.end.el.style.display = 'none';
        }
        return;
    }
    const ui = ensureTouchHandles(h);
    if (ui.drag && ((ui.drag.which === 'start' && !sVis) || (ui.drag.which === 'end' && !eVis))) {
        cancelTouchHandleDrag(h, true);
    }
    const box = h.canvas.getBoundingClientRect();
    ui.root.style.display = '';
    if (sVis) {
        const hPx = Math.max(4, sy1 - sy0);
        ui.start.anchor.x = sx; ui.start.anchor.top = sy0; ui.start.anchor.bottom = sy1;
        ui.start.el.style.left = `${box.left + sx - 22}px`;
        ui.start.el.style.top = `${box.top + sy0 - 28}px`;
        ui.start.stem.style.top = '28px';
        ui.start.stem.style.height = `${hPx}px`;
        ui.start.el.style.display = '';
    } else {
        ui.start.el.style.display = 'none';
    }
    if (eVis) {
        const hPx = Math.max(4, ey1 - ey0);
        ui.end.anchor.x = ex; ui.end.anchor.top = ey0; ui.end.anchor.bottom = ey1;
        ui.end.el.style.left = `${box.left + ex - 22}px`;
        ui.end.el.style.top = `${box.top + ey1 - 16}px`;
        ui.end.stem.style.top = `${16 - hPx}px`;
        ui.end.stem.style.height = `${hPx}px`;
        ui.end.el.style.display = '';
    } else {
        ui.end.el.style.display = 'none';
    }
}

function cancelCaptured(id, cancelFn) {
    if (id != null && typeof cancelFn === 'function') {
        try { cancelFn.call(globalThis, id); } catch {}
    }
}

export function cancelTouchHoldConfirm(h) {
    const pending = h.touchHoldConfirm;
    if (!pending) return;
    h.touchHoldConfirm = null;
    pending.cancelled = true;
    const { raf, cancelRaf, timer, cancelTimer } = pending;
    pending.raf = null;
    pending.cancelRaf = null;
    pending.timer = null;
    pending.cancelTimer = null;
    cancelCaptured(raf, cancelRaf);
    if (pending.controller) pending.controller.abort();
    cancelCaptured(timer, cancelTimer);
}

// Waits two animation frames and a trailing user-visible macrotask (re-yielding up to 2 turns if
// input is pending) before confirming a due touch hold. After a main-thread stall, the first rAF
// commits any overdue frame from the stall (flushing compositor/browser acks), the second rAF
// runs on a fresh post-stall BeginMainFrame after rAF-aligned touchmove and discrete pointerup
// delivery so stalled taps never mis-fire as long presses on Chromium, and `user-visible` priority
// avoids `background` scheduler throttling once both frames have cleared.
export function scheduleTouchHoldConfirm(h, attempt) {
    cancelTouchHoldConfirm(h);
    if (h.disposed) return;
    const token = { cancelled: false, raf: null, cancelRaf: null, controller: null, timer: null, cancelTimer: null };
    h.touchHoldConfirm = token;
    let yields = 0;
    const isCancelled = () => token.cancelled || h.disposed || h.touchHoldConfirm !== token;
    const run = () => {
        token.controller = null;
        token.timer = null;
        token.cancelTimer = null;
        if (isCancelled()) return;
        if (yields < 2 && globalThis.navigator?.scheduling?.isInputPending?.({ includeContinuous: true })) {
            yields += 1;
            scheduleTask();
            return;
        }
        h.touchHoldConfirm = null;
        if (h.sendFast) h.sendFast(FAST_TOUCH_HOLD_CONFIRM, attempt >>> 0, 0, 0);
        else h.send({ kind: 'touch_hold_confirm', attempt });
    };
    const scheduleTask = () => {
        if (typeof globalThis.scheduler?.postTask === 'function') {
            const controller = typeof AbortController === 'function' ? new AbortController() : null;
            token.controller = controller;
            const opts = controller ? { priority: 'user-visible', signal: controller.signal } : { priority: 'user-visible' };
            Promise.resolve(globalThis.scheduler.postTask(run, opts)).catch(() => {});
        } else {
            const setFn = globalThis.setTimeout;
            const cancelFn = typeof globalThis.clearTimeout === 'function' ? globalThis.clearTimeout : null;
            let fired = false;
            const id = setFn.call(globalThis, () => { fired = true; run(); }, 0);
            if (isCancelled()) cancelCaptured(id, cancelFn);
            else if (!fired) { token.cancelTimer = cancelFn; token.timer = id; }
        }
    };
    const armRaf = (cb) => {
        const host = rafHostOf(handleWin(h));
        const rafFn = host.requestAnimationFrame;
        if (typeof rafFn !== 'function') return false;
        const rawCancel = typeof host.cancelAnimationFrame === 'function' ? host.cancelAnimationFrame : null;
        const cancelFn = rawCancel && host !== globalThis ? rawCancel.bind(host) : rawCancel;
        let fired = false;
        const id = rafFn.call(host, () => { fired = true; cb(); });
        if (isCancelled()) cancelCaptured(id, cancelFn);
        else if (!fired) { token.cancelRaf = cancelFn; token.raf = id; }
        return true;
    };
    if (!armRaf(() => {
        token.raf = null;
        token.cancelRaf = null;
        if (isCancelled()) return;
        if (!armRaf(() => {
            token.raf = null;
            token.cancelRaf = null;
            if (isCancelled()) return;
            scheduleTask();
        })) {
            scheduleTask();
        }
    })) {
        scheduleTask();
    }
}

// Cancels any pending post-scroll settle timer or post-frame idle mirror flush.
export function cancelA11y(h) {
    const timer = h.a11yTimer;
    if (timer) {
        h.a11yTimer = null;
        cancelCaptured(timer.id, timer.cancel);
    }
    const idle = h.a11yIdle;
    if (idle) {
        h.a11yIdle = null;
        cancelCaptured(idle.idleId, idle.cancelIdle);
        cancelCaptured(idle.timerId, idle.cancelTimer);
    }
}

const A11Y_IDLE_MIN_FALLBACK_MS = 250;
const A11Y_IDLE_BACKSTOP_GRACE_MS = 50;

// Schedules a post-frame idle mirror flush off `rAF` (`requestIdleCallback` with bounded timeout).
// When `requestIdleCallback` is available, only arm a backstop timer at `>= timeoutMs` (at least
// 250-300 ms) in case Blink stalls `requestIdleCallback` past `{ timeout }` after an idle WebGL2
// frame — never clamping to 16 ms while busy. Where `requestIdleCallback` is absent, fall back
// to a bounded `setTimeout` at `>= timeoutMs` (at least 250 ms).
export function scheduleA11yIdle(h, attempt = 0, timeoutMs = A11Y_IDLE_MIN_FALLBACK_MS) {
    cancelA11y(h);
    const entry = { idleId: null, cancelIdle: null, timerId: null, cancelTimer: null };
    h.a11yIdle = entry;
    const due = () => {
        if (h.a11yIdle !== entry) return;
        h.a11yIdle = null;
        cancelCaptured(entry.idleId, entry.cancelIdle);
        cancelCaptured(entry.timerId, entry.cancelTimer);
        if (!h.disposed) {
            if (h.sendFast) h.sendFast(FAST_A11Y_IDLE, attempt >>> 0, 0, 0);
            else h.send({ kind: 'a11y_idle', attempt });
        }
    };
    const idleTimeoutMs = Number.isFinite(timeoutMs) && timeoutMs > 0
        ? timeoutMs
        : A11Y_IDLE_MIN_FALLBACK_MS;
    const win = handleWin(h);
    const ricHost = typeof win?.requestIdleCallback === 'function' ? win : globalThis;
    const ricFn = typeof ricHost.requestIdleCallback === 'function' ? ricHost.requestIdleCallback : null;
    const rawCancelIdle = ricFn && typeof ricHost.cancelIdleCallback === 'function' ? ricHost.cancelIdleCallback : null;
    const cancelIdle = rawCancelIdle && ricHost !== globalThis ? rawCancelIdle.bind(ricHost) : rawCancelIdle;
    if (ricFn) {
        const backstopMs = Math.max(idleTimeoutMs + A11Y_IDLE_BACKSTOP_GRACE_MS, A11Y_IDLE_MIN_FALLBACK_MS);
        const setFn = globalThis.setTimeout;
        const cancelTimer = typeof globalThis.clearTimeout === 'function' ? globalThis.clearTimeout : null;
        const timerId = setFn.call(globalThis, due, backstopMs);
        if (h.a11yIdle !== entry) { cancelCaptured(timerId, cancelTimer); return; }
        entry.timerId = timerId;
        entry.cancelTimer = cancelTimer;
        const idleId = ricFn.call(ricHost, due, { timeout: idleTimeoutMs });
        if (h.a11yIdle !== entry) { cancelCaptured(idleId, cancelIdle); return; }
        entry.idleId = idleId;
        entry.cancelIdle = cancelIdle;
    } else {
        const fallbackMs = Math.max(idleTimeoutMs, A11Y_IDLE_MIN_FALLBACK_MS);
        const setFn = globalThis.setTimeout;
        const cancelTimer = typeof globalThis.clearTimeout === 'function' ? globalThis.clearTimeout : null;
        const timerId = setFn.call(globalThis, due, fallbackMs);
        if (h.a11yIdle !== entry) { cancelCaptured(timerId, cancelTimer); return; }
        entry.timerId = timerId;
        entry.cancelTimer = cancelTimer;
    }
}

// Arms or resets the post-scroll settle timer so mirror updates wait until scrolling rests.
export function scheduleA11y(h, attempt = 0, delayMs = 150) {
    cancelA11y(h);
    const entry = { id: null, cancel: null };
    h.a11yTimer = entry;
    const setFn = globalThis.setTimeout;
    const cancelFn = typeof globalThis.clearTimeout === 'function' ? globalThis.clearTimeout : null;
    const id = setFn.call(globalThis, () => {
        if (h.a11yTimer !== entry) return;
        h.a11yTimer = null;
        if (!h.disposed) {
            if (h.sendFast) h.sendFast(FAST_A11Y_SETTLE, attempt >>> 0, 0, 0);
            else h.send({ kind: 'a11y_settle', attempt });
        }
    }, delayMs);
    if (h.a11yTimer !== entry) { cancelCaptured(id, cancelFn); return; }
    entry.id = id;
    entry.cancel = cancelFn;
}

// Until the first frame presents, keep a page's canvas overlapping the viewport so
// IntersectionObserver does not leave it stuck occluded while `sync_band` waits for a frame.
function keepPageCanvasInView(h) {
    if (!h.page || h.presented || h.disposed) return;
    const win = handleWin(h);
    const y = win?.scrollY;
    const viewH = win?.innerHeight ?? globalThis.innerHeight;
    if (!Number.isFinite(y) || !Number.isFinite(viewH) || viewH <= 0) return;
    const r = h.canvas.getBoundingClientRect?.();
    if (!r || !(r.bottom > r.top)) return;
    const top = Math.max(0, y);
    if (r.bottom <= 0 || r.top >= viewH) {
        h.canvas.style.transform = `translate3d(0,${top}px,0)`;
    }
    // Before `syncPage` sizes the `overflow: clip` band wrapper (or when the static export is
    // taller than the initial layout), keep it covering the scrolled viewport so it does not clip
    // the canvas out of IntersectionObserver.
    if (h.band && top > 0 && h.pageHeight <= top) {
        const docH = handleDoc(h)?.documentElement?.scrollHeight;
        const targetH = Number.isFinite(docH) && docH > top ? docH : top + viewH;
        const curH = parseFloat(h.band.style.height) || 0;
        if (targetH > curH) h.band.style.height = `${targetH}px`;
    }
}

// A page's height and whether a Rune control has the keyboard (scroll keys are the page's
// when none has).
export function syncPage(h, height, focused) {
    h.focused = focused;
    h.pageHeight = height;
    h.a11y.style.height = `${height}px`;
    if (h.webImages) h.webImages.style.height = `${height}px`;
    if (h.nativeViews) h.nativeViews.style.height = `${height}px`;
    if (h.nativeViewsUnder) h.nativeViewsUnder.style.height = `${height}px`;
    if (h.nativeViewsShield) h.nativeViewsShield.style.height = `${height}px`;
    // The clipper is as tall as the page, so the band's overscan past the document's end is
    // clipped instead of making the page scrollable past its foot.
    if (h.band && h.band.style.height !== `${height}px`) h.band.style.height = `${height}px`;
    if (h.page && !h.presented) keepPageCanvasInView(h);
    if (h.inhibitShortcutsWanted) reconcileKeyboardLock(h);
}

function ensureWebImagesLayer(h) {
    const document = handleDoc(h);
    if (h.webImages) return h.webImages;
    const layer = document.createElement('div');
    layer.setAttribute('data-rune-web-images', '');
    layer.setAttribute('aria-hidden', 'true');
    if (h.page) {
        layer.style.cssText = `position:absolute;left:0;top:0;width:100%;height:${h.pageHeight || 0}px;overflow:hidden;overflow:clip;pointer-events:none;z-index:1;`;
    } else if (h.embedded && canvasParentContainer(h.canvas)) {
        layer.style.cssText = 'position:absolute;inset:0;overflow:hidden;pointer-events:none;z-index:1;';
    } else {
        layer.style.cssText = 'position:fixed;inset:0;overflow:hidden;pointer-events:none;z-index:1;';
    }
    if (h.keyboardShiftY > 0) {
        layer.style.transform = `translate3d(0, ${-h.keyboardShiftY}px, 0)`;
    }
    // Place directly before a11y (same z-index, earlier in DOM order) so the images sit above
    // the canvas while the a11y mirror stays above them for selection and focus outlines.
    const a11yParent = h.a11y?.parentNode ?? h.a11y?.parentElement ?? null;
    if (a11yParent) a11yParent.insertBefore(layer, h.a11y);
    else canvasRootContainer(h.canvas).append(layer);
    h.webImages = layer;
    syncEmbeddedMirrorBox(h);
    return layer;
}

// Synchronizes display-only cross-origin `<img>` elements (`El::web_image`, `El::web_image_fit`)
// with Rune's per-frame layout and nested clips without setting `crossOrigin` or reading pixels.
export function syncWebImages(h, json) {
    const document = handleDoc(h);
    if (h.disposed) return;
    const items = json ? JSON.parse(json) : [];
    if (!items.length) {
        if (h.webImages) {
            for (const entry of h.webImageNodes.values()) (entry.clips[0] ?? entry.img).remove();
            h.webImageNodes.clear();
            h.webImages.remove();
            h.webImages = null;
        }
        return;
    }
    const layer = ensureWebImagesLayer(h);
    const seen = new Set();
    let cursor = layer.firstElementChild;
    for (const item of items) {
        seen.add(item.id);
        let entry = h.webImageNodes.get(item.id);
        if (!entry) {
            const img = document.createElement('img');
            img.alt = '';
            img.decoding = 'async';
            img.draggable = false;
            img.setAttribute('aria-hidden', 'true');
            img.setAttribute('data-rune-web-image', item.id);
            entry = { img, clips: [], url: '' };
            h.webImageNodes.set(item.id, entry);
        }
        const specs = [];
        if (item.c) specs.push([item.c[0], item.c[1], item.c[2], item.c[3], 0, 0, 0, 0]);
        if (item.rc) {
            for (const rc of item.rc) specs.push(rc);
        }
        const dropped = entry.clips.length > specs.length ? entry.clips.splice(specs.length) : [];
        while (entry.clips.length < specs.length) {
            entry.clips.push(document.createElement('div'));
        }
        const rootEl = entry.clips.length > 0 ? entry.clips[0] : entry.img;
        if (cursor === rootEl) {
            cursor = cursor.nextElementSibling;
        } else {
            while (cursor && (cursor === entry.img || dropped.includes(cursor))) {
                cursor = cursor.nextElementSibling;
            }
        }
        for (let k = 0; k < entry.clips.length; k++) {
            const nextChild = k + 1 < entry.clips.length ? entry.clips[k + 1] : entry.img;
            if (nextChild.parentElement !== entry.clips[k]) entry.clips[k].insertBefore(nextChild, null);
        }
        if (rootEl.parentElement !== layer || rootEl.nextElementSibling !== cursor) {
            layer.insertBefore(rootEl, cursor);
        }
        for (const old of dropped) old.remove();

        let ox = 0;
        let oy = 0;
        for (let k = 0; k < specs.length; k++) {
            const [cx, cy, cw, ch, tl, tr, br, bl] = specs[k];
            const el = entry.clips[k];
            let css = `position:absolute;left:${cx - ox}px;top:${cy - oy}px;width:${cw}px;height:${ch}px;overflow:hidden;pointer-events:none;`;
            if (tl || tr || br || bl) css += `border-radius:${tl}px ${tr}px ${br}px ${bl}px;`;
            if (el.style.cssText !== css) el.style.cssText = css;
            ox = cx;
            oy = cy;
        }
        if (entry.url !== item.u) {
            entry.url = item.u;
            entry.img.src = item.u;
        }
        const [x, y, w, hPx] = item.r;
        const fit = item.f ?? 'fill';
        const pos = item.p ?? '50% 50%';
        let css = item.m
            ? `position:absolute;left:0;top:0;width:${w}px;height:${hPx}px;transform-origin:0 0;transform:matrix(${item.m[0]},${item.m[1]},${item.m[2]},${item.m[3]},${item.m[4] - ox},${item.m[5] - oy});`
            : `position:absolute;left:${x - ox}px;top:${y - oy}px;width:${w}px;height:${hPx}px;`;
        css += `display:block;margin:0;padding:0;border:0;max-width:none;max-height:none;object-fit:${fit};object-position:${pos};pointer-events:none;user-select:none;-webkit-user-select:none;-webkit-user-drag:none;`;
        if (item.rad) css += `border-radius:${item.rad[0]}px ${item.rad[1]}px ${item.rad[2]}px ${item.rad[3]}px;`;
        if (item.n) css += 'image-rendering:pixelated;';
        if (item.o !== undefined) css += `opacity:${item.o};`;
        if (entry.img.style.cssText !== css) entry.img.style.cssText = css;
    }
    for (const [id, entry] of h.webImageNodes) {
        if (!seen.has(id)) {
            (entry.clips[0] ?? entry.img).remove();
            h.webImageNodes.delete(id);
        }
    }
}
const NATIVE_VIEW_STYLE_CSS = '[data-rune-native-view-container]>*{position:absolute;inset:0;width:100%;height:100%;box-sizing:border-box}';
const NATIVE_VIEW_CLIP_BASE_CSS = 'position:absolute;left:0;top:0;display:none;overflow:hidden;box-sizing:border-box;margin:0;padding:0;border:0;pointer-events:none;';
const NATIVE_VIEW_INNER_BASE_CSS = 'position:absolute;left:0;top:0;width:0;height:0;overflow:hidden;box-sizing:border-box;margin:0;padding:0;border:0;pointer-events:auto;';
const NATIVE_VIEW_SENTINEL_CSS = 'position:absolute;width:1px;height:1px;opacity:0;overflow:hidden;pointer-events:none;clip-path:inset(50%);';
const NV_UPDATE_STRIDE = 14;
const NV_FLAG_INERT = 1;
const NV_FLAG_OCCLUDED = 2;
const NV_FLAG_HAS_CLIP_PATH = 4;
const NV_FLAG_CLIP_PATH_CHANGED = 8;
const NV_FLAG_HIDE = 16;
const NV_FLAG_UNDER = 32;
const NATIVE_VIEW_FOCUSABLE_TAGS = new Set(['IFRAME', 'BUTTON', 'INPUT', 'SELECT', 'TEXTAREA']);
const NATIVE_VIEW_IGNORED_KEYS = new Set(['Process', 'Dead', 'Unidentified', 'Shift', 'Control', 'Alt', 'Meta', 'AltGraph']);
const activeNativeViewBridges = new Set();
const nativeViewCanvasBridges = new WeakMap();
// Maps `data-rune-slot` name -> ordered list of `{ h, slot }` currently mounted (last wins).
const namedNativeViewSlots = new Map();
let installedSlotLookup = null;

function lookupNativeViewSlot(name) {
    if (typeof name !== 'string' || name.length === 0) return null;
    const list = namedNativeViewSlots.get(name);
    if (!list || list.length === 0) return null;
    return list[list.length - 1].slot.containerEl ?? null;
}

function ensureGlobalSlotLookup() {
    if (!installedSlotLookup) installedSlotLookup = lookupNativeViewSlot;
    try {
        if (!globalThis.rune || typeof globalThis.rune !== 'object') {
            globalThis.rune = {};
        }
        globalThis.rune.slot = installedSlotLookup;
    } catch {}
}

function cleanupGlobalSlotLookupIfEmpty() {
    if (activeNativeViewBridges.size !== 0 || namedNativeViewSlots.size !== 0 || !installedSlotLookup) return;
    try {
        if (globalThis.rune && globalThis.rune.slot === installedSlotLookup) {
            delete globalThis.rune.slot;
        }
    } catch {}
    installedSlotLookup = null;
}

function registerNativeViewBridge(h) {
    activeNativeViewBridges.add(h);
    if (h.canvas && (typeof h.canvas === 'object' || typeof h.canvas === 'function')) {
        nativeViewCanvasBridges.set(h.canvas, h);
    }
    ensureGlobalSlotLookup();
}

function unregisterNativeViewBridge(h) {
    activeNativeViewBridges.delete(h);
    if (h.canvas && nativeViewCanvasBridges.get(h.canvas) === h) {
        nativeViewCanvasBridges.delete(h.canvas);
    }
    cleanupGlobalSlotLookupIfEmpty();
}

function dispatchNativeViewSlotEvent(h, type, name) {
    if (!name) return;
    let target = h.canvas;
    if (target && target.isConnected === false && h.nvSlotHost && h.nvSlotHost.isConnected !== false) {
        target = h.nvSlotHost;
    }
    if (!target || typeof target.dispatchEvent !== 'function') return;
    const EventCtor = target.ownerDocument?.defaultView?.CustomEvent ?? globalThis.CustomEvent;
    if (typeof EventCtor !== 'function') return;
    try {
        const event = new EventCtor(type, { detail: { name }, bubbles: true, composed: true });
        target.dispatchEvent(event);
    } catch (err) {
        globalThis.console?.error?.(err);
    }
}

function unmountNamedNativeViewSlot(h, slot, pendingEvents) {
    const name = slot.mountedName;
    if (!name) return pendingEvents;
    slot.mountedName = null;
    const list = namedNativeViewSlots.get(name);
    if (list) {
        const idx = list.findIndex(entry => entry.slot === slot);
        if (idx !== -1) list.splice(idx, 1);
        if (list.length === 0) namedNativeViewSlots.delete(name);
    }
    const out = pendingEvents ?? [];
    out.push(['runeslotunmount', name]);
    return out;
}

function mountNamedNativeViewSlot(h, slot, pendingEvents) {
    const raw = slot.containerEl?.getAttribute?.('data-rune-slot');
    const name = typeof raw === 'string' && raw.length > 0 ? raw : null;
    if (slot.mountedName === name) return pendingEvents;
    let out = pendingEvents;
    if (slot.mountedName) out = unmountNamedNativeViewSlot(h, slot, out);
    if (!name) return out;
    ensureGlobalSlotLookup();
    let list = namedNativeViewSlots.get(name);
    if (!list) {
        list = [];
        namedNativeViewSlots.set(name, list);
    }
    list.push({ h, slot });
    slot.mountedName = name;
    out = out ?? [];
    out.push(['runeslotmount', name]);
    return out;
}

function flushNativeViewSlotEvents(h, pendingEvents) {
    if (!pendingEvents) return;
    for (let i = 0; i < pendingEvents.length; i++) {
        dispatchNativeViewSlotEvent(h, pendingEvents[i][0], pendingEvents[i][1]);
    }
}

function isNativeViewEditableTarget(target, stopAt) {
    let cur = target?.nodeType === 3 ? (target.parentElement ?? target.parentNode) : target;
    if (!cur) return false;
    const tag = cur.tagName;
    if (tag === 'INPUT' || tag === 'TEXTAREA' || tag === 'SELECT') return true;
    while (cur && cur !== stopAt) {
        if (cur.isContentEditable) return true;
        const ce = cur.getAttribute?.('contenteditable');
        if (ce !== null && ce !== undefined) return String(ce).toLowerCase() !== 'false';
        cur = cur.parentElement ?? cur.parentNode;
    }
    return false;
}

// Returns the currently mounted container `<div>` for a named `NativeView` slot, or `null`.
export function getNativeViewSlot(name) {
    return lookupNativeViewSlot(name);
}

// Synchronously detaches hosted native views and fires `runeslotunmount` for `canvas` before an
// island's owned `<canvas>` is removed from its host container.
export function detachNativeViewsForCanvas(canvas) {
    if (!canvas) return;
    const h = nativeViewCanvasBridges.get(canvas);
    if (!h) return;
    h.nvClosed = true;
    detachNativeViews(h);
}

function isOwnedNativeViewLayer(h, node) {
    return !!node && ((h.nativeViews && node === h.nativeViews) || (h.nativeViewsUnder && node === h.nativeViewsUnder));
}

function isNativeViewTarget(h, target) {
    if (!target) return false;
    return (!!h.nativeViews && (target === h.nativeViews || !!h.nativeViews.contains?.(target)))
        || (!!h.nativeViewsUnder && (target === h.nativeViewsUnder || !!h.nativeViewsUnder.contains?.(target)));
}

function findNativeViewSlotId(h, node) {
    let cur = node;
    while (cur && !isOwnedNativeViewLayer(h, cur)) {
        const id = cur.getAttribute?.('data-rune-native-view-id');
        if (id) return id;
        cur = cur.parentElement;
    }
    return null;
}

function slotHoldsFocus(h, slot) {
    const active = activeElementIn(h);
    if (!active || !slot?.clipEl) return false;
    return active === slot.clipEl || active === slot.containerEl || !!slot.clipEl.contains?.(active);
}

function disarmNativeViewSentinels(h, id = null) {
    if (id !== null) {
        const slot = h.nativeViewSlots.get(id);
        if (slot) {
            slot.startSentinel.tabIndex = -1;
            slot.endSentinel.tabIndex = -1;
        }
        if (h.nativeViewFocusedId === id) h.nativeViewFocusedId = null;
        return;
    }
    for (const slot of h.nativeViewSlots.values()) {
        slot.startSentinel.tabIndex = -1;
        slot.endSentinel.tabIndex = -1;
    }
    h.nativeViewFocusedId = null;
}

function armNativeViewSentinels(h, id) {
    if (h.nativeViewFocusedId && h.nativeViewFocusedId !== id) {
        disarmNativeViewSentinels(h, h.nativeViewFocusedId);
    }
    const slot = h.nativeViewSlots.get(id);
    if (!slot || !slot.visible || slot.inert || slot.fullyOccluded) return;
    slot.startSentinel.tabIndex = 0;
    slot.endSentinel.tabIndex = 0;
    h.nativeViewFocusedId = id;
}

function noteNativeViewIframeFocus(h) {
    if (h.disposed || (!h.nativeViews && !h.nativeViewsUnder) || h.nvEntering || h.nvReclaiming) return;
    const check = () => {
        if (h.disposed || (!h.nativeViews && !h.nativeViewsUnder) || h.nvEntering || h.nvReclaiming) return;
        const active = activeElementIn(h);
        if (!active || !isNativeViewTarget(h, active)) return;
        const id = findNativeViewSlotId(h, active);
        if (!id) return;
        const slot = h.nativeViewSlots.get(id);
        if (!slot) return;
        if (active === slot.startSentinel || active === slot.endSentinel) return;
        if (h.nativeViewFocusedId === id) return;
        armNativeViewSentinels(h, id);
        h.send({ kind: 'native_view_focus', event: 'clicked_in', id });
    };
    check();
    queueMicrotask(check);
}

function isNativeViewNodeHidden(el) {
    if (!el || el.hidden || el.inert || el.hasAttribute?.('inert')) return true;
    const st = el.style;
    if (st && (st.display === 'none' || st.visibility === 'hidden')) return true;
    return false;
}

function isNativeViewFocusable(el) {
    if (!el || el.disabled || typeof el.focus !== 'function') return false;
    if (el.hasAttribute?.('data-rune-nv-sentinel')) return false;
    const tag = el.tagName;
    if (tag === 'INPUT' && el.type === 'hidden') return false;
    const rawTab = el.getAttribute?.('tabindex');
    if (rawTab !== null && rawTab !== undefined && rawTab !== '') {
        const parsed = Number.parseInt(rawTab, 10);
        if (Number.isFinite(parsed)) return parsed >= 0;
    }
    if (typeof el.tabIndex === 'number' && el.tabIndex < 0) return false;
    if (NATIVE_VIEW_FOCUSABLE_TAGS.has(tag)) return true;
    if (tag === 'A' && (el.hasAttribute?.('href') || (typeof el.href === 'string' && el.href.length > 0))) return true;
    if ((tag === 'AUDIO' || tag === 'VIDEO') && (el.controls || el.hasAttribute?.('controls'))) return true;
    const ce = el.getAttribute?.('contenteditable');
    if (ce !== null && ce !== undefined && ce.toLowerCase() !== 'false') return true;
    return false;
}

function* iterNativeViewFocusables(root, backward = false) {
    const kids = root?.children;
    if (!kids?.length) return;
    if (!backward) {
        const stack = [];
        for (let i = kids.length - 1; i >= 0; i--) stack.push(kids[i]);
        while (stack.length) {
            const node = stack.pop();
            if (isNativeViewNodeHidden(node)) continue;
            if (isNativeViewFocusable(node)) yield node;
            const next = node.children;
            if (next?.length) {
                for (let i = next.length - 1; i >= 0; i--) stack.push(next[i]);
            }
        }
        return;
    }
    const stack = [];
    const expanded = [];
    for (let i = 0; i < kids.length; i++) {
        stack.push(kids[i]);
        expanded.push(false);
    }
    while (stack.length) {
        const node = stack.pop();
        const done = expanded.pop();
        if (done) {
            if (isNativeViewFocusable(node)) yield node;
            continue;
        }
        if (isNativeViewNodeHidden(node)) continue;
        stack.push(node);
        expanded.push(true);
        const next = node.children;
        if (next?.length) {
            for (let i = 0; i < next.length; i++) {
                stack.push(next[i]);
                expanded.push(false);
            }
        }
    }
}

function firstNativeViewFocusable(root, backward = false) {
    for (const el of iterNativeViewFocusables(root, backward)) return el;
    return null;
}

function canScrollNativeViewAncestors(target, stopAt, dx, dy) {
    let cur = target;
    while (cur && cur !== stopAt) {
        const cs = computedStyleOf(cur);
        const oy = cs?.overflowY || cur.style?.overflowY || cur.style?.overflow || '';
        const ox = cs?.overflowX || cur.style?.overflowX || cur.style?.overflow || '';
        if (dy !== 0 && (oy === 'auto' || oy === 'scroll') && typeof cur.scrollHeight === 'number' && typeof cur.clientHeight === 'number' && cur.scrollHeight > cur.clientHeight + 1) {
            const top = cur.scrollTop ?? 0;
            if ((dy > 0 && top + cur.clientHeight < cur.scrollHeight - 1) || (dy < 0 && top > 1)) return true;
        }
        if (dx !== 0 && (ox === 'auto' || ox === 'scroll') && typeof cur.scrollWidth === 'number' && typeof cur.clientWidth === 'number' && cur.scrollWidth > cur.clientWidth + 1) {
            const left = cur.scrollLeft ?? 0;
            if ((dx > 0 && left + cur.clientWidth < cur.scrollWidth - 1) || (dx < 0 && left > 1)) return true;
        }
        cur = cur.parentElement;
    }
    return false;
}

function restoreRuneFocusFromNativeView(h) {
    if (h.disposed) return;
    if (h.key || h.appIme) return;
    if (h.preserveHostFocus && !h.runeFocused) {
        const active = activeElementIn(h);
        if (active && typeof active.blur === 'function') {
            try { active.blur(); } catch {}
        }
        return;
    }
    if (!h.page) {
        try { h.canvas.focus({ preventScroll: true }); } catch {}
        return;
    }
    const active = activeElementIn(h);
    if (active && isNativeViewTarget(h, active) && typeof active.blur === 'function') {
        try { active.blur(); } catch {}
    }
}

function scheduleNativeViewReclaim(h, targetId, forceIfBody = false) {
    const document = handleDoc(h);
    const gen = ++h.nvFocusGen;
    queueMicrotask(() => {
        if (h.disposed || h.nvFocusGen !== gen) return;
        const active = activeElementIn(h);
        let inside = false;
        if (targetId !== null && targetId !== undefined) {
            const slot = h.nativeViewSlots.get(String(targetId));
            inside = slot ? slotHoldsFocus(h, slot) : false;
        } else {
            inside = !!(active && isNativeViewTarget(h, active));
        }
        const fellToBody = forceIfBody && (!active || active === document.body || active === document.documentElement);
        disarmNativeViewSentinels(h, targetId !== null && targetId !== undefined ? String(targetId) : null);
        if (!inside && !fellToBody) return;
        h.nvReclaiming = true;
        try {
            restoreRuneFocusFromNativeView(h);
        } finally {
            h.nvReclaiming = false;
        }
    });
}

function ensureNativeViewStyle(h) {
    const document = handleDoc(h);
    const target = shadowParentOf(h.canvas) || canvasStyleRoot(h.canvas);
    if (!h.nativeViewStyle && target) {
        const style = document.createElement('style');
        style.setAttribute('data-rune-native-view-style', '');
        style.textContent = NATIVE_VIEW_STYLE_CSS;
        if (typeof target.append === 'function') target.append(style);
        else if (typeof target.insertBefore === 'function') target.insertBefore(style, null);
        h.nativeViewStyle = style;
    }
}

function nativeViewLayerCss(h, zIndex, extra = '') {
    if (h.page) {
        return `position:absolute;left:0;top:0;width:100%;height:${h.pageHeight || 0}px;overflow:hidden;overflow:clip;pointer-events:none;z-index:${zIndex};${extra}`;
    }
    if (h.embedded && (canvasParentContainer(h.canvas) || shadowParentOf(h.canvas))) {
        return `position:absolute;inset:0;overflow:hidden;pointer-events:none;z-index:${zIndex};${extra}`;
    }
    return `position:fixed;inset:0;overflow:hidden;pointer-events:none;z-index:${zIndex};${extra}`;
}

function attachNativeViewLayerListeners(h, layer) {
    const document = handleDoc(h);
    const listenLayer = (name, handler, options) => {
        layer.addEventListener(name, handler, options);
        h.nvListeners.push(() => layer.removeEventListener(name, handler, options));
    };
    listenLayer('focusin', event => {
        if (h.disposed || h.nvReclaiming) return;
        const target = event.target;
        const id = findNativeViewSlotId(h, target);
        if (!id) return;
        const sentinel = target?.getAttribute?.('data-rune-nv-sentinel');
        if (sentinel === 'start' || sentinel === 'end') {
            disarmNativeViewSentinels(h, id);
            h.tabExiting = false;
            h.send({ kind: 'native_view_focus', event: 'tabbed_out', id, backward: sentinel === 'start' });
            if (h.preserveHostFocus && h.tabExiting) {
                h.tabExiting = false;
                handOffCanvasTabExit(h, target);
            }
            return;
        }
        armNativeViewSentinels(h, id);
        if (h.nvEntering === id) return;
        h.send({ kind: 'native_view_focus', event: 'clicked_in', id });
    });
    listenLayer('focusout', event => {
        if (h.disposed || h.nvEntering || h.nvReclaiming) return;
        const id = findNativeViewSlotId(h, event.target);
        if (!id) return;
        const slot = h.nativeViewSlots.get(id);
        const related = event.relatedTarget;
        if (related && slot && (related === slot.clipEl || slot.clipEl.contains?.(related))) return;
        disarmNativeViewSentinels(h, id);
        if (ownsFocusTarget(h, related)) return;
        if (!h.syncing && !ownsFocusTarget(h, blurTarget(h, event, event.target))) h.clearMods?.();
        queueMicrotask(() => {
            if (h.disposed || h.nvEntering || h.nvReclaiming) return;
            const active = activeElementIn(h);
            if (ownsFocusTarget(h, active)) return;
            if (typeof document.hasFocus === 'function' && !document.hasFocus()) return;
            h.send({ kind: 'native_view_focus', event: 'blurred', id });
        });
    });
    listenLayer('keydown', event => {
        if (h.disposed || event.isComposing || event.keyCode === 229) return;
        const id = findNativeViewSlotId(h, event.target);
        if (!id) return;
        const slot = h.nativeViewSlots.get(id);
        if (!slot || !slot.visible || slot.inert || slot.fullyOccluded) return;
        if (event.key === 'Tab' && !event.ctrlKey && !event.metaKey && !event.altKey) {
            const boundary = firstNativeViewFocusable(slot.containerEl, !event.shiftKey);
            if (!boundary) return;
            const atBoundary = event.target === boundary || event.target === slot.containerEl;
            if (!atBoundary) return;
            if (!h.preserveHostFocus) event.preventDefault?.();
            disarmNativeViewSentinels(h, id);
            h.tabExiting = false;
            h.send({ kind: 'native_view_focus', event: 'tabbed_out', id, backward: !!event.shiftKey });
            if (h.preserveHostFocus) {
                if (h.tabExiting) {
                    h.tabExiting = false;
                    handOffCanvasTabExit(h, event.target);
                } else {
                    event.preventDefault?.();
                }
            }
            return;
        }
        if (event.defaultPrevented) return;
        if (!slot.clipEl.hasAttribute?.('data-rune-forwards-keys')) return;
        if (event.target?.hasAttribute?.('data-rune-nv-sentinel')) return;
        if (typeof event.key !== 'string' || NATIVE_VIEW_IGNORED_KEYS.has(event.key)) return;
        if (!h.mediaKeys && MEDIA_KEYS.includes(event.key)) return;
        h.keyUsed = false;
        h.tabExiting = false;
        h.send({
            kind: 'key',
            key: event.key,
            code: event.code ?? '',
            shift: !!event.shiftKey,
            ctrl: !!event.ctrlKey,
            alt: !!event.altKey,
            meta: !!event.metaKey,
            repeat: !!event.repeat,
            native_view: true,
            editable: isNativeViewEditableTarget(event.target, slot.clipEl),
        });
        const used = h.keyUsed;
        h.keyUsed = false;
        h.tabExiting = false;
        if (used) event.preventDefault?.();
    });
    listenLayer('wheel', event => {
        if (h.disposed || h.forwarding || event.defaultPrevented) return;
        const targetEl = event.target?.nodeType === 1 ? event.target : event.target?.parentElement;
        const passesScroll = !!(targetEl?.closest?.('[data-rune-passes-scroll]'));
        if (!passesScroll && canScrollNativeViewAncestors(event.target, layer, event.deltaX ?? 0, event.deltaY ?? 0)) return;
        forwardWheelToCanvas(h, event);
    }, { passive: false });
}

function ensureNativeViewsLayer(h) {
    const document = handleDoc(h);
    if (h.nativeViews) return h.nativeViews;
    const layer = document.createElement('div');
    layer.setAttribute('data-rune-native-views', '');
    if (h.canvas.id) layer.setAttribute('data-rune-canvas-id', h.canvas.id);
    layer.style.cssText = nativeViewLayerCss(h, 2);
    if (h.keyboardShiftY > 0) {
        layer.style.transform = `translate3d(0, ${-h.keyboardShiftY}px, 0)`;
    }
    const canvasShadow = shadowParentOf(h.canvas);
    const a11yParent = h.a11y?.parentElement || shadowParentOf(h.a11y) || h.a11y?.parentNode || null;
    if (canvasShadow && a11yParent !== canvasShadow) {
        canvasShadow.insertBefore(layer, (h.nativeViewsShield ? h.nativeViewsShield.nextElementSibling : h.canvas.nextElementSibling) ?? null);
    } else if (a11yParent) {
        a11yParent.insertBefore(layer, h.a11y.nextElementSibling ?? h.a11y.nextSibling ?? null);
    } else {
        canvasRootContainer(h.canvas).append(layer);
    }
    ensureNativeViewStyle(h);
    attachNativeViewLayerListeners(h, layer);
    h.nativeViews = layer;
    syncEmbeddedMirrorBox(h);
    return layer;
}

function ensureNativeViewsUnderLayer(h) {
    const document = handleDoc(h);
    if (h.nativeViewsUnder) return h.nativeViewsUnder;
    const layer = document.createElement('div');
    layer.setAttribute('data-rune-native-views-under', '');
    if (h.canvas.id) layer.setAttribute('data-rune-canvas-id', h.canvas.id);
    layer.style.cssText = nativeViewLayerCss(h, -1);
    if (h.keyboardShiftY > 0) {
        layer.style.transform = `translate3d(0, ${-h.keyboardShiftY}px, 0)`;
    }
    let anchor;
    if (h.page && h.band && (h.band.parentElement || shadowParentOf(h.band))) {
        anchor = h.band;
    } else {
        const prev = h.canvas.previousElementSibling;
        const isUnderlayCpu = prev?.hasAttribute?.('data-rune-cpu') && !prev?.hasAttribute?.('data-rune-canvas');
        anchor = isUnderlayCpu ? prev : h.canvas;
    }
    const shadow = shadowParentOf(anchor);
    const parent = anchor.parentElement || shadow || document.body;
    if (parent === anchor.parentElement || parent === shadow) parent.insertBefore(layer, anchor);
    else parent.insertBefore(layer, parent.firstElementChild);
    // Isolate a stacking context on the canvas container (or ShadowRoot.host, since ShadowRoot
    // is not an Element and rejects `getComputedStyle`) so `z-index: -1` stays above the
    // container's own background and never slips behind surrounding host-page layers.
    const isoTarget = shadow ? shadow.host : parent;
    if (isoTarget && isoTarget.style && isoTarget.nodeType !== 11 && !h.nvIsoHost) {
        const computed = computedStyleOf(isoTarget);
        if (!computed || computed.isolation !== 'isolate') {
            h.nvIsoHost = isoTarget;
            h.nvIsoBefore = isoTarget.style.isolation ?? '';
            isoTarget.style.isolation = 'isolate';
        }
    }
    ensureNativeViewStyle(h);
    attachNativeViewLayerListeners(h, layer);
    h.nativeViewsUnder = layer;
    syncEmbeddedMirrorBox(h);
    return layer;
}

function ensureNativeViewsShield(h) {
    const document = handleDoc(h);
    if (h.nativeViewsShield) return h.nativeViewsShield;
    const shield = document.createElement('div');
    shield.setAttribute('data-rune-native-views-shield', '');
    shield.setAttribute('aria-hidden', 'true');
    if (h.canvas.id) shield.setAttribute('data-rune-canvas-id', h.canvas.id);
    const touchAction = h.page ? 'pan-y pinch-zoom' : 'none';
    shield.style.cssText = nativeViewLayerCss(
        h,
        1,
        `display:none;touch-action:${touchAction};user-select:none;-webkit-user-select:none;`,
    );
    if (h.keyboardShiftY > 0) {
        shield.style.transform = `translate3d(0, ${-h.keyboardShiftY}px, 0)`;
    }
    const canvasShadow = shadowParentOf(h.canvas);
    const webImgParent = h.webImages ? (h.webImages.parentElement || shadowParentOf(h.webImages)) : null;
    const a11yParent = h.a11y ? (h.a11y.parentElement || shadowParentOf(h.a11y)) : null;
    const ref = h.webImages && webImgParent === a11yParent ? h.webImages : h.a11y;
    const refParent = ref ? (ref.parentElement || shadowParentOf(ref)) : null;
    if (canvasShadow && refParent !== canvasShadow) {
        canvasShadow.insertBefore(shield, h.canvas.nextElementSibling ?? null);
    } else if (refParent) {
        refParent.insertBefore(shield, ref);
    } else {
        document.body.append(shield);
    }
    const syncCursor = () => {
        const next = h.canvas?.style?.cursor ?? '';
        if (shield.style.cursor !== next) shield.style.cursor = next;
    };
    const listenShield = (name, handler, options) => {
        shield.addEventListener(name, handler, options);
        h.nvListeners.push(() => shield.removeEventListener(name, handler, options));
    };
    listenShield('pointerdown', event => {
        if (h.disposed || h.forwarding) return;
        event.preventDefault?.();
        if (typeof event.pointerId === 'number' && event.pointerType !== 'touch') {
            try { shield.setPointerCapture?.(event.pointerId); } catch {}
        }
        if (hasNativeViewFocus(h)) restoreRuneFocusFromNativeView(h);
        forwardPointerToCanvas(h, 'pointerdown', event);
        syncCursor();
    });
    listenShield('pointermove', event => {
        if (h.disposed || h.forwarding) return;
        forwardPointerToCanvas(h, 'pointermove', event);
        syncCursor();
    }, { passive: true });
    for (const type of ['pointerup', 'pointercancel']) {
        listenShield(type, event => {
            if (h.disposed || h.forwarding) return;
            if (typeof event.pointerId === 'number') {
                try { shield.releasePointerCapture?.(event.pointerId); } catch {}
            }
            forwardPointerToCanvas(h, type, event);
            syncCursor();
        }, { passive: true });
    }
    for (const type of ['pointerover', 'pointerout']) {
        listenShield(type, event => {
            if (h.disposed || h.forwarding) return;
            forwardPointerToCanvas(h, type, event);
            if (type === 'pointerover') syncCursor();
        }, { passive: true });
    }
    listenShield('mousedown', event => {
        if (!h.disposed && !h.forwarding) event.preventDefault?.();
    });
    listenShield('auxclick', event => {
        if (!h.disposed && !h.forwarding && event.button === 1) event.preventDefault?.();
    });
    listenShield('contextmenu', event => {
        if (!h.disposed && !h.forwarding && !h.page) event.preventDefault?.();
    });
    listenShield('wheel', event => {
        if (h.disposed || h.forwarding || event.defaultPrevented) return;
        forwardWheelToCanvas(h, event);
    }, { passive: false });
    h.nativeViewsShield = shield;
    syncEmbeddedMirrorBox(h);
    return shield;
}

function syncCanvasAndShieldPointerEvents(h) {
    if (h.disposed) return;
    const wantIntercept = !h.clickThroughEmpty || h.ctIntercepting;
    if (h.nvShieldActive && h.nativeViewsShield) {
        const ss = h.nativeViewsShield.style;
        const nextPe = wantIntercept ? 'auto' : 'none';
        if (ss.display !== 'block') ss.display = 'block';
        if (ss.pointerEvents !== nextPe) ss.pointerEvents = nextPe;
        if (h.canvas?.style && h.canvas.style.pointerEvents !== 'none') {
            h.canvas.style.pointerEvents = 'none';
        }
        return;
    }
    if (h.nativeViewsShield) {
        const ss = h.nativeViewsShield.style;
        if (ss.display !== 'none') ss.display = 'none';
        if (ss.pointerEvents !== 'none') ss.pointerEvents = 'none';
    }
    if (h.clickThroughEmpty) {
        if (h.canvas?.style) h.canvas.style.pointerEvents = h.ctIntercepting ? 'auto' : 'none';
    } else if (h.nvCanvasPeBefore !== null) {
        if (h.canvas?.style) h.canvas.style.pointerEvents = h.nvCanvasPeBefore;
        h.nvCanvasPeBefore = null;
    }
}

function applyNativeViewsShield(h, clipPath) {
    const active = typeof clipPath === 'string' && clipPath.length > 0;
    if (!active) {
        h.nvShieldActive = false;
        h.nvShieldClipPath = '';
        if (h.nativeViewsShield && h.nativeViewsShield.style.clipPath !== '') {
            h.nativeViewsShield.style.clipPath = '';
        }
        syncCanvasAndShieldPointerEvents(h);
        return;
    }
    const shield = ensureNativeViewsShield(h);
    if (!h.nvShieldActive && !h.clickThroughEmpty && h.nvCanvasPeBefore === null) {
        h.nvCanvasPeBefore = h.canvas?.style?.pointerEvents ?? '';
    }
    h.nvShieldActive = true;
    if (h.nvShieldClipPath !== clipPath) {
        h.nvShieldClipPath = clipPath;
        shield.style.clipPath = clipPath;
    }
    const cursor = h.canvas?.style?.cursor ?? '';
    if (shield.style.cursor !== cursor) shield.style.cursor = cursor;
    syncCanvasAndShieldPointerEvents(h);
}

// Attaches a Rust-owned `NativeView` slot's `(clipEl, containerEl)` pair into the canvas-aligned
// `[data-rune-native-views]` overlay layer with Tab boundary sentinels.
export function attachNativeView(h, id, clipEl, containerEl, under = false) {
    const document = handleDoc(h);
    if (h.disposed || h.nvClosed || !clipEl || !containerEl) return;
    const key = String(id);
    const isUnder = !!under;
    const layer = isUnder ? ensureNativeViewsUnderLayer(h) : ensureNativeViewsLayer(h);
    const existing = h.nativeViewSlots.get(key);
    let pendingSlotEvents = null;
    if (existing) {
        pendingSlotEvents = unmountNamedNativeViewSlot(h, existing, pendingSlotEvents);
        existing.startSentinel.remove();
        existing.endSentinel.remove();
    }
    const startSentinel = document.createElement('div');
    startSentinel.setAttribute('data-rune-nv-sentinel', 'start');
    startSentinel.setAttribute('aria-hidden', 'true');
    startSentinel.tabIndex = -1;
    startSentinel.style.cssText = NATIVE_VIEW_SENTINEL_CSS;
    const endSentinel = document.createElement('div');
    endSentinel.setAttribute('data-rune-nv-sentinel', 'end');
    endSentinel.setAttribute('aria-hidden', 'true');
    endSentinel.tabIndex = -1;
    endSentinel.style.cssText = NATIVE_VIEW_SENTINEL_CSS;

    clipEl.style.cssText = NATIVE_VIEW_CLIP_BASE_CSS;
    clipEl.inert = true;
    containerEl.style.cssText = NATIVE_VIEW_INNER_BASE_CSS;

    if (containerEl.parentElement !== clipEl) clipEl.insertBefore(containerEl, null);
    clipEl.insertBefore(startSentinel, containerEl);
    clipEl.insertBefore(endSentinel, null);
    if (clipEl.parentElement !== layer) layer.insertBefore(clipEl, null);
    h.nativeViewSlots.set(key, {
        id: key,
        clipEl,
        containerEl,
        startSentinel,
        endSentinel,
        visible: false,
        inert: true,
        fullyOccluded: false,
        under: isUnder,
        mountedName: null,
        cur: {
            display: 'none',
            vis: '',
            pe: '',
            z: '',
            o: '',
            cp: '',
            ct: '',
            cw: '',
            ch: '',
            inert: true,
            it: '',
            iw: '',
            ih: '',
            ipe: '',
            r: '',
        },
    });
    flushNativeViewSlotEvents(h, pendingSlotEvents);
}

// Synchronizes changed and hidden `El::native_view` DOM wrappers from a flat stride-14 `f64`
// buffer (plus NUL-delimited changed `clip-path` strings) without reparenting live iframes or
// rewriting `style.cssText`.
export function syncNativeViews(h, scale, prune, updates, clipPaths, shieldChanged = false, shieldClipPath = '') {
    if (h.disposed || h.nvClosed) return;
    let pendingSlotEvents = null;
    if (prune) {
        for (const [id, slot] of h.nativeViewSlots) {
            if (!isOwnedNativeViewLayer(h, slot.clipEl.parentElement)) {
                if (h.nativeViewFocusedId === id) h.nativeViewFocusedId = null;
                pendingSlotEvents = unmountNamedNativeViewSlot(h, slot, pendingSlotEvents);
                h.nativeViewSlots.delete(id);
            }
        }
    }
    const len = updates ? updates.length : 0;
    if (len < NV_UPDATE_STRIDE || (!h.nativeViews && !h.nativeViewsUnder)) {
        if (shieldChanged) applyNativeViewsShield(h, shieldClipPath);
        flushNativeViewSlotEvents(h, pendingSlotEvents);
        return;
    }
    const winDpr = handleWin(h)?.devicePixelRatio ?? globalThis.devicePixelRatio;
    const s = (scale > 0 && Number.isFinite(scale))
        ? scale
        : (winDpr > 0 ? winDpr : 1);
    const snap = v => (Math.round(v * s) / s) || 0;
    const cpStr = clipPaths || '';
    let clipCursor = 0;
    let needsReclaim = false;

    for (let off = 0; off + NV_UPDATE_STRIDE <= len; off += NV_UPDATE_STRIDE) {
        const idLo = updates[off];
        const idHi = updates[off + 1];
        const flags = updates[off + 12];
        const id = idHi === 0 ? String(idLo) : (BigInt(idLo >>> 0) | (BigInt(idHi >>> 0) << 32n)).toString();
        const isHide = (flags & NV_FLAG_HIDE) !== 0;
        const cpChanged = !isHide && (flags & NV_FLAG_CLIP_PATH_CHANGED) !== 0;
        const hasCp = !isHide && (flags & NV_FLAG_HAS_CLIP_PATH) !== 0;
        let nextCp = '';
        if (cpChanged && hasCp) {
            const end = cpStr.indexOf('\0', clipCursor);
            if (end === -1) {
                nextCp = cpStr.slice(clipCursor);
                clipCursor = cpStr.length;
            } else {
                nextCp = cpStr.slice(clipCursor, end);
                clipCursor = end + 1;
            }
        }
        const slot = h.nativeViewSlots.get(id);
        if (!slot) continue;
        if (!isOwnedNativeViewLayer(h, slot.clipEl.parentElement)) {
            if (h.nativeViewFocusedId === id) h.nativeViewFocusedId = null;
            pendingSlotEvents = unmountNamedNativeViewSlot(h, slot, pendingSlotEvents);
            h.nativeViewSlots.delete(id);
            continue;
        }
        const cur = slot.cur;
        const cs = slot.clipEl.style;

        if (isHide) {
            if (slot.visible) {
                if (slotHoldsFocus(h, slot)) needsReclaim = true;
                disarmNativeViewSentinels(h, id);
                if (cur.display !== 'none') { cur.display = 'none'; cs.display = 'none'; }
                if (cur.pe !== 'none') { cur.pe = 'none'; cs.pointerEvents = 'none'; }
                if (!cur.inert) { cur.inert = true; slot.clipEl.inert = true; }
                slot.visible = false;
                slot.inert = true;
                slot.fullyOccluded = false;
            }
            pendingSlotEvents = unmountNamedNativeViewSlot(h, slot, pendingSlotEvents);
            continue;
        }

        const cx = updates[off + 2];
        const cy = updates[off + 3];
        const cw = updates[off + 4];
        const ch = updates[off + 5];
        const ix = updates[off + 6];
        const iy = updates[off + 7];
        const iw = updates[off + 8];
        const ih = updates[off + 9];
        const rad = updates[off + 10];
        const opacity = updates[off + 11];
        const z = updates[off + 13];
        const inert = (flags & NV_FLAG_INERT) !== 0;
        const occ = (flags & NV_FLAG_OCCLUDED) !== 0;
        const isUnder = (flags & NV_FLAG_UNDER) !== 0;
        const interactive = !inert && !occ;
        const targetLayer = isUnder ? ensureNativeViewsUnderLayer(h) : ensureNativeViewsLayer(h);
        if (slot.clipEl.parentElement !== targetLayer) {
            targetLayer.insertBefore(slot.clipEl, null);
        }
        slot.under = isUnder;

        if ((inert || occ) && slotHoldsFocus(h, slot)) {
            disarmNativeViewSentinels(h, id);
            needsReclaim = true;
        }

        const scx = snap(cx);
        const scy = snap(cy);
        const ct = `translate3d(${scx}px,${scy}px,0)`;
        const cwStr = `${cw}px`;
        const chStr = `${ch}px`;
        // Under-hosted slots remain visible when covered so translucent scrims/overlays draw over them.
        const vis = (occ && !isUnder) ? 'hidden' : 'visible';
        const pe = interactive ? 'auto' : 'none';
        const zStr = String(z);
        const oStr = opacity < 0.999 ? String(opacity) : '';
        if (cur.ct !== ct) { cur.ct = ct; cs.transform = ct; }
        if (cur.cw !== cwStr) { cur.cw = cwStr; cs.width = cwStr; }
        if (cur.ch !== chStr) { cur.ch = chStr; cs.height = chStr; }
        if (cur.display !== 'block') { cur.display = 'block'; cs.display = 'block'; }
        if (cur.vis !== vis) { cur.vis = vis; cs.visibility = vis; }
        if (cur.pe !== pe) { cur.pe = pe; cs.pointerEvents = pe; }
        if (cur.z !== zStr) { cur.z = zStr; cs.zIndex = zStr; }
        if (cur.o !== oStr) { cur.o = oStr; cs.opacity = oStr; }
        if (cpChanged && cur.cp !== nextCp) {
            cur.cp = nextCp;
            cs.clipPath = nextCp;
        }
        const nextInert = !interactive;
        if (cur.inert !== nextInert) { cur.inert = nextInert; slot.clipEl.inert = nextInert; }

        const is = slot.containerEl.style;
        const six = (snap(cx + ix) - scx) || 0;
        const siy = (snap(cy + iy) - scy) || 0;
        const it = `translate3d(${six}px,${siy}px,0)`;
        const iwStr = `${iw}px`;
        const ihStr = `${ih}px`;
        const rStr = rad >= 0.05 ? `${rad}px` : '';
        if (cur.it !== it) { cur.it = it; is.transform = it; }
        if (cur.iw !== iwStr) { cur.iw = iwStr; is.width = iwStr; }
        if (cur.ih !== ihStr) { cur.ih = ihStr; is.height = ihStr; }
        if (cur.ipe !== pe) { cur.ipe = pe; is.pointerEvents = pe; }
        if (cur.r !== rStr) { cur.r = rStr; is.borderRadius = rStr; }

        slot.visible = true;
        slot.inert = inert;
        slot.fullyOccluded = occ;
        pendingSlotEvents = mountNamedNativeViewSlot(h, slot, pendingSlotEvents);
    }
    if (shieldChanged) applyNativeViewsShield(h, shieldClipPath);
    else if (h.nvShieldActive && h.nativeViewsShield) {
        const cursor = h.canvas?.style?.cursor ?? '';
        if (h.nativeViewsShield.style.cursor !== cursor) h.nativeViewsShield.style.cursor = cursor;
    }
    if (needsReclaim) scheduleNativeViewReclaim(h, null, true);
    flushNativeViewSlotEvents(h, pendingSlotEvents);
}

// Executes a deferred Rune -> DOM focus command (`enter` or `reclaim`) on the next microtask.
export function focusNativeView(h, json) {
    if (h.disposed || !json) return;
    const cmd = JSON.parse(json);
    if (cmd.kind === 'reclaim') {
        scheduleNativeViewReclaim(h, cmd.id ?? null, false);
        return;
    }
    if (cmd.kind !== 'enter') return;
    const id = String(cmd.id);
    const seq = cmd.seq;
    const backward = !!cmd.backward;
    const gen = ++h.nvFocusGen;
    queueMicrotask(() => {
        if (h.disposed || h.nvFocusGen !== gen) return;
        const slot = h.nativeViewSlots.get(id);
        if (!slot || !slot.visible || slot.inert || slot.fullyOccluded || !isOwnedNativeViewLayer(h, slot.clipEl.parentElement)) {
            h.send({ kind: 'native_view_focus', event: 'refused', id, seq });
            return;
        }
        restoreBridgeSubtreesAfterTabExit(h);
        let accepted = false;
        h.nvEntering = id;
        try {
            for (const cand of iterNativeViewFocusables(slot.containerEl, backward)) {
                try { cand.focus({ preventScroll: true }); } catch {}
                const active = activeElementIn(h);
                if (active === cand || (active && slot.containerEl.contains?.(active))) {
                    accepted = true;
                    break;
                }
            }
        } finally {
            h.nvEntering = null;
        }
        if (accepted) {
            armNativeViewSentinels(h, id);
            h.send({ kind: 'native_view_focus', event: 'entered', id, seq });
        } else {
            restoreRuneFocusFromNativeView(h);
            h.send({ kind: 'native_view_focus', event: 'refused', id, seq });
        }
    });
}

// Whether browser DOM focus currently sits inside any hosted native view on this bridge.
export function hasNativeViewFocus(h) {
    if (h.disposed || (!h.nativeViews && !h.nativeViewsUnder)) return false;
    const active = activeElementIn(h);
    return !!(active && isNativeViewTarget(h, active));
}

// Detaches all hosted native view wrappers (preserving live app-owned containers and children)
// and tears down the `[data-rune-native-views]` layer and its listeners.
export function detachNativeViews(h) {
    h.nvFocusGen += 1;
    h.nativeViewFocusedId = null;
    for (const off of h.nvListeners) off();
    h.nvListeners.length = 0;
    let pendingSlotEvents = null;
    for (const slot of h.nativeViewSlots.values()) {
        pendingSlotEvents = unmountNamedNativeViewSlot(h, slot, pendingSlotEvents);
        slot.startSentinel.remove();
        slot.endSentinel.remove();
        if (isOwnedNativeViewLayer(h, slot.clipEl.parentElement)) slot.clipEl.remove();
    }
    h.nativeViewSlots.clear();
    h.nativeViews?.remove();
    h.nativeViews = null;
    h.nativeViewsUnder?.remove();
    h.nativeViewsUnder = null;
    h.nativeViewsShield?.remove();
    h.nativeViewsShield = null;
    h.nvShieldActive = false;
    h.nvShieldClipPath = '';
    if (!h.clickThroughEmpty && h.nvCanvasPeBefore !== null) {
        if (h.canvas?.style) h.canvas.style.pointerEvents = h.nvCanvasPeBefore;
        h.nvCanvasPeBefore = null;
    }
    if (h.nvIsoHost) {
        h.nvIsoHost.style.isolation = h.nvIsoBefore;
        h.nvIsoHost = null;
        h.nvIsoBefore = '';
    }
    h.nativeViewStyle?.remove();
    h.nativeViewStyle = null;
    flushNativeViewSlotEvents(h, pendingSlotEvents);
}

// Detects how this browser represents `Element.scrollLeft` on a `direction: rtl` container:
// - 'negative': 0 at the right (start) edge, -(scrollWidth - clientWidth) at the left (end) edge
//   (CSSOM View standard: Chromium >= 85, Firefox, Safari >= 15.4).
// - 'reverse':  0 at the right (start) edge, +(scrollWidth - clientWidth) at the left (end) edge
//   (legacy Edge / IE).
// - 'default':  +(scrollWidth - clientWidth) at the right (start) edge, 0 at the left (end) edge
//   (legacy Blink / WebKit).
let rtlScrollType = null;
function detectRtlScrollType() {
    if (rtlScrollType) return rtlScrollType;
    const host = document.body ?? document.documentElement;
    if (!host) return 'negative';
    const outer = document.createElement('div');
    outer.dir = 'rtl';
    outer.style.cssText = 'position:fixed;top:-9999px;left:-9999px;width:40px;height:40px;overflow-x:scroll;overflow-y:hidden;scrollbar-width:none;visibility:hidden;pointer-events:none;';
    const inner = document.createElement('div');
    inner.style.cssText = 'width:80px;height:1px;';
    outer.append(inner);
    host.append(outer);
    let type = 'negative';
    if (outer.scrollWidth > outer.clientWidth) {
        if (outer.scrollLeft > 0) {
            type = 'default';
        } else {
            outer.scrollLeft = 1;
            type = outer.scrollLeft === 0 ? 'negative' : 'reverse';
        }
        rtlScrollType = type;
    }
    outer.remove();
    return type;
}

function isRtl(el) {
    if (el.dir === 'rtl') return true;
    if (el.dir === 'ltr') return false;
    return computedStyleOf(el)?.direction === 'rtl';
}

// Normalizes `el.scrollLeft` into Rune's logical horizontal scroll offset (0 at the inline-start
// edge, growing toward the inline-end edge up to `scrollWidth - clientWidth`).
function readScrollX(el) {
    const raw = el.scrollLeft;
    if (!Number.isFinite(raw)) return 0;
    const max = Math.max(0, el.scrollWidth - el.clientWidth);
    if (!isRtl(el)) return Math.min(Math.max(raw, 0), max);
    const type = detectRtlScrollType();
    const logical = type === 'negative' ? -raw : type === 'default' ? max - raw : raw;
    return Math.min(Math.max(logical, 0), max);
}

// Converts Rune's logical horizontal scroll offset (`0..=max`) into the DOM `scrollLeft` value
// expected by `el`'s direction and browser RTL scroll model.
function domScrollLeft(el, x) {
    if (!Number.isFinite(x)) return 0;
    const max = Math.max(0, el.scrollWidth - el.clientWidth);
    const clamped = Math.min(Math.max(x, 0), max);
    if (!isRtl(el)) return clamped;
    const type = detectRtlScrollType();
    if (type === 'negative') return clamped === 0 ? 0 : -clamped;
    if (type === 'default') return max - clamped;
    return clamped;
}

// A horizontal viewport Rune scrolled itself (a wheel, a key): move the mirror's container to
// match, so the two stay the same text. The container's own scroll event echoes back the same
// offset, which Rune ignores.
export function syncScrollX(h, path, x, rtl) {
    const el = h.scrollEls.get(path);
    if (!el) return;
    if (rtl !== undefined) {
        const dir = rtl ? 'rtl' : 'ltr';
        if (el.dir !== dir) el.dir = dir;
    }
    const target = domScrollLeft(el, x);
    if (Math.abs(el.scrollLeft - target) > 0.5) el.scrollLeft = target;
}

// Rune's first frame is on screen: the canvas announces `runepresent`, and a page swaps its
// static export (`[data-rune-static]`) for the live mirror, keeping the section that was at
// the top of the window where it was. The export is hidden, not removed: removing the
// element a browser counted as the largest contentful paint takes the metric away. It goes
// two frames later (the canvas covers it by then), as a phone may not have painted the page
// before Rune's first frame, and content never painted can't count at all.
export function presented(h) {
    if (h.disposed || h.presented) return;
    h.presented = true;
    if (h.page && h.band && h.pageHeight > 0 && h.band.style.height !== `${h.pageHeight}px`) {
        h.band.style.height = `${h.pageHeight}px`;
    }
    const win = handleWin(h);
    const EventCtor = win?.CustomEvent ?? globalThis.CustomEvent;
    if (typeof EventCtor === 'function') {
        h.canvas.dispatchEvent(new EventCtor('runepresent', { bubbles: true }));
    }
    const rafHost = rafHostOf(win);
    if (typeof rafHost.requestAnimationFrame === 'function') rafHost.requestAnimationFrame(() => rafHost.requestAnimationFrame(() => {
        if (h.disposed) return;
        h.staticReady = true;
        dropStatic(h);
    }));
}

// CSSOM `CSS.escape` for `#id` selectors (leading digits, `-<digit>`, lone `-`, etc.).
export function cssEscape(value) {
    const s = String(value);
    if (typeof globalThis.CSS?.escape === 'function') return globalThis.CSS.escape(s);
    let out = '';
    for (let i = 0; i < s.length; i++) {
        const code = s.charCodeAt(i);
        if (code === 0) { out += '\uFFFD'; continue; }
        if (
            (code >= 0x0001 && code <= 0x001f)
            || code === 0x007f
            || (i === 0 && code >= 0x0030 && code <= 0x0039)
            || (i === 1 && code >= 0x0030 && code <= 0x0039 && s.charCodeAt(0) === 0x002d)
        ) {
            out += `\\${code.toString(16)} `;
            continue;
        }
        if (i === 0 && s.length === 1 && code === 0x002d) { out += '\\-'; continue; }
        if (
            code >= 0x0080
            || code === 0x002d || code === 0x005f
            || (code >= 0x0030 && code <= 0x0039)
            || (code >= 0x0041 && code <= 0x005a)
            || (code >= 0x0061 && code <= 0x007a)
        ) {
            out += s.charAt(i);
        } else {
            out += `\\${s.charAt(i)}`;
        }
    }
    return out;
}

function isPinnedInExport(el, exported) {
    for (let cur = el; cur; cur = cur.parentElement) {
        const pos = computedStyleOf(cur)?.position;
        if (pos === 'sticky' || pos === 'fixed') return true;
        if (cur === exported) break;
    }
    return false;
}

function dropStatic(h) {
    const document = handleDoc(h);
    const window = handleWin(h);
    if (h.disposed || h.swapped) return;
    if (h.holdStaticForA11y && !h.a11yFlushed) return;
    const parts = [...document.querySelectorAll('[data-rune-static]')];
    const exported = parts.find((el) => el.tagName !== 'STYLE');
    if (!exported) {
        for (const el of parts) {
            if (el.tagName === 'STYLE') el.remove();
        }
        h.swapped = true;
        return;
    }
    // A finger is down, or the page is still coasting: hiding the export would take it out of the
    // page's flow under a scroll that is under way, and iOS stops momentum dead when the scroll
    // position moves underneath it. The touchend or the next scroll arms the retry.
    if (h.page) {
        if (h.touchDown) return;
        if (performance.now() - h.lastScrollAt < 120) { deferStatic(h); return; }
    }
    h.swapped = true;
    if (h.page) {
        const rawScroll = exported.getAttribute?.('data-rune-scroll-y');
        if (rawScroll !== null && rawScroll !== undefined && rawScroll !== '') {
            const savedScrollY = Number(rawScroll);
            if (Number.isFinite(savedScrollY) && savedScrollY > 0 && !(window.scrollY > 0) && typeof window.scrollTo === 'function') {
                window.scrollTo({ top: savedScrollY, behavior: 'instant' });
            }
        }
    }
    let anchor = null, offset = 0;
    if (h.page && window.scrollY > 0) {
        for (const el of exported.querySelectorAll('[id]')) {
            const r = el.getBoundingClientRect();
            if (r.bottom > 0 && !isPinnedInExport(el, exported)) { anchor = el.id; offset = r.top; break; }
        }
    }
    let focusedId = null;
    let focusedInsideStatic = false;
    const active = document.activeElement;
    if (active && active !== document.body && exported.contains?.(active)) {
        focusedInsideStatic = true;
        for (let cur = active; cur && cur !== exported.parentElement; cur = cur.parentElement) {
            if (cur.id) { focusedId = cur.id; break; }
            if (cur === exported) break;
        }
    }
    for (const el of parts) {
        if (el.tagName === 'STYLE') { el.remove(); continue; }
        // Out of the page's flow, find, focus and accessibility tree, its ids the mirror's.
        el.style.cssText = 'position:absolute;top:0;left:0;width:0;height:0;overflow:hidden;visibility:hidden;';
        el.inert = true;
        el.setAttribute('aria-hidden', 'true');
        el.removeAttribute('id');
        for (const named of el.querySelectorAll('[id]')) named.removeAttribute('id');
        el.removeAttribute('data-rune-static');
        el.removeAttribute('data-rune-scroll-y');
        el.setAttribute('data-rune-static-hidden', '');
    }
    const live = anchor && h.a11y.querySelector(`#${cssEscape(anchor)}`);
    if (live) {
        const delta = live.getBoundingClientRect().top - offset;
        // The export's CSS and the live layout differ by a pixel or two here and there; taking the
        // page's scroll for that would stop a flick for nothing.
        if (Math.abs(delta) > 2 && typeof window.scrollTo === 'function') window.scrollTo({ top: window.scrollY + delta, behavior: 'instant' });
    }
    if (focusedInsideStatic) {
        const target = focusedId && h.a11y.querySelector(`#${cssEscape(focusedId)}`);
        if (target && typeof target.focus === 'function') {
            target.focus({ preventScroll: true });
        } else if (!h.page && typeof h.canvas?.focus === 'function') {
            h.canvas.focus({ preventScroll: true });
        }
    }
}

// Swaps once the page has settled. Only a scroll or a touch arms it, so a still page doesn't poll.
function deferStatic(h) {
    if (h.staticTimer || h.swapped || !h.presented || h.disposed) return;
    h.staticTimer = setTimeout(() => { h.staticTimer = 0; if (!h.disposed) dropStatic(h); }, 150);
}

export function activate(h) {
    // Keep DOM focus inside an open Rune popup menu until it closes.
    if (typeof h.menu?.done === 'function') return;
    // A page's canvas is `tabindex="-1"`: focusing it on a tap would only drop the reader's text
    // selection or a link's focus. An input that took the keyboard still gets it.
    if (h.page && !h.key && !h.appIme) return;
    if (h.preserveHostFocus && !h.key && !h.appIme && !h.runeFocused) return;
    restoreBridgeSubtreesAfterTabExit(h);
    if (h.preserveHostFocus) rememberHostFocus(h);
    if (h.key || h.appIme) focusInput(h, true);
    else if (activeElementIn(h) !== h.canvas) h.canvas.focus({ preventScroll: true });
}

// Browser `File` handles a paste or drop offered the focused field, by id, for
// `rune::clipboard::WebFile`: Rust holds only the id, name, type and size. Nothing is read
// until the app asks. Rust claims each handle while it handles the event (`claimWebFile`) and
// releases it when its last `WebFile` drops; `settleFiles` lets go of any handle the event
// offered but Rust didn't claim (a paste Rust dropped), so no handle outlives both.
const MAX_WEB_FILES = 32;
// Maximum files offered in a single canvas `file_drop` to `El::on_drop_file_handles`.
const MAX_DROP_FILES = 1024;
// The largest dropped text file whose contents a drop pastes as text (1 MiB).
const MAX_DROP_TEXT = 1048576;
const webFiles = new Map();
let nextWebFile = 1;
function offerFiles(files) {
    const out = [];
    for (const file of [...(files ?? [])].slice(0, MAX_WEB_FILES)) {
        const id = nextWebFile++;
        webFiles.set(id, { file, claimed: false });
        out.push({ id, name: file.name ?? '', type: file.type ?? '', size: file.size ?? 0 });
    }
    return out;
}
function settleFiles(offered) {
    for (const { id } of offered) if (webFiles.get(id)?.claimed === false) webFiles.delete(id);
}

export function claimWebFile(id) {
    const entry = webFiles.get(id);
    if (!entry || entry.claimed) return false;
    entry.claimed = true;
    return true;
}

export function webFile(id) { return webFiles.get(id)?.file; }

export function releaseWebFile(id) { webFiles.delete(id); }

export async function readWebFile(id, max) {
    const file = webFiles.get(id)?.file;
    return file && file.size <= max ? new Uint8Array(await file.arrayBuffer()) : undefined;
}

async function transcodePastedImage(file, max) {
    if (typeof globalThis.createImageBitmap !== 'function') return undefined;
    let bitmap;
    try {
        bitmap = await globalThis.createImageBitmap(file);
    } catch {
        return undefined;
    }
    let canvas;
    try {
        const w = bitmap.width | 0, bh = bitmap.height | 0;
        if (w <= 0 || bh <= 0 || w * bh > MAX_IMAGE_PIXELS) return undefined;
        const [tw, th] = fitTranscodeSize(w, bh);
        const encode = async (ew, eh) => {
            if (!canvas) {
                if (typeof globalThis.OffscreenCanvas === 'function') {
                    canvas = new globalThis.OffscreenCanvas(ew, eh);
                } else if (typeof globalThis.document?.createElement === 'function') {
                    canvas = globalThis.document.createElement('canvas');
                    canvas.width = ew;
                    canvas.height = eh;
                }
            } else {
                canvas.width = ew;
                canvas.height = eh;
            }
            const ctx = canvas?.getContext('2d');
            if (!ctx) return { done: true, bytes: undefined };
            ctx.drawImage(bitmap, 0, 0, ew, eh);
            let out = null;
            if (typeof canvas.convertToBlob === 'function') {
                out = await canvas.convertToBlob({ type: 'image/png' });
            } else if (typeof canvas.toBlob === 'function') {
                out = await new Promise((resolve) => canvas.toBlob(resolve, 'image/png'));
            }
            if (!out || out.size <= 0) return { done: true, bytes: undefined };
            if (out.size <= max) return { done: true, bytes: new Uint8Array(await out.arrayBuffer()) };
            return { done: false, bytes: undefined };
        };
        const first = await encode(tw, th);
        if (first.done) return first.bytes;
        const rw = Math.max(1, Math.floor(tw * 0.5));
        const rh = Math.max(1, Math.floor(th * 0.5));
        if (rw === tw && rh === th) return undefined;
        return (await encode(rw, rh)).bytes;
    } catch {
        return undefined;
    } finally {
        if (canvas) { try { canvas.width = 0; canvas.height = 0; } catch {} }
        bitmap.close?.();
    }
}

export async function pastedImage(h, max) {
    const file = h.image;
    h.image = undefined;
    if (!file) return undefined;
    const type = String(file.type ?? '').toLowerCase();
    if (!type || type === 'image/png') {
        return file.size <= max ? new Uint8Array(await file.arrayBuffer()) : undefined;
    }
    if (isRasterImageType(type)) return transcodePastedImage(file, max);
    return undefined;
}

// Browser file handles opened through `Tx::pick_file`, `Tx::pick_files`, and
// `Tx::pick_save_file`: Rust holds only the id and display name; nothing is read until the
// app asks, and the last `FileHandle` clone dropping calls `releasePickedFile(id)`.
const pickedFiles = new Map();
let nextPickedFile = 1;

const MIME_PATTERN_RE = /^[a-z0-9!#$%&'+.^_`|~-]+\/(?:\*|[a-z0-9!#$%&'+.^_`|~-]+)$/i;

function parsePickerFilterEntry(raw) {
    const trimmed = String(raw ?? "").trim();
    if (!trimmed || trimmed === "*" || trimmed === "*.*" || trimmed === "*/*") return null;
    if (trimmed.includes("/")) {
        return MIME_PATTERN_RE.test(trimmed) ? { kind: "mime", value: trimmed.toLowerCase() } : null;
    }
    const ext = trimmed.replace(/^[* .]+/, "").trim();
    return ext && ext !== "*" ? { kind: "ext", value: `.${ext}` } : null;
}

function formatPickerAccept(filters) {
    const tokens = [];
    for (const f of filters ?? []) {
        for (const raw of f?.extensions ?? []) {
            const parsed = parsePickerFilterEntry(raw);
            if (parsed) tokens.push(parsed.value);
        }
    }
    return [...new Set(tokens)].join(",");
}

function formatFsaTypes(filters) {
    const out = [];
    for (const f of filters ?? []) {
        const mimes = [];
        const exts = [];
        for (const raw of f?.extensions ?? []) {
            const parsed = parsePickerFilterEntry(raw);
            if (!parsed) continue;
            if (parsed.kind === "mime") mimes.push(parsed.value);
            else exts.push(parsed.value);
        }
        const uniqueMimes = [...new Set(mimes)];
        const uniqueExts = [...new Set(exts)];
        if (!uniqueMimes.length && !uniqueExts.length) continue;
        const accept = {};
        if (uniqueMimes.length) {
            uniqueMimes.forEach((mime, i) => {
                accept[mime] = i === 0 ? uniqueExts : [];
            });
        } else {
            accept["application/octet-stream"] = uniqueExts;
        }
        const description = String(f?.name ?? "").trim() || [...uniqueMimes, ...uniqueExts].join(", ");
        out.push({ description, accept });
    }
    return out;
}

function offerPickedFiles(entries) {
    const out = [];
    for (const entry of entries) {
        const id = nextPickedFile++;
        pickedFiles.set(id, Object.assign({ claimed: false }, entry));
        const item = { id, name: entry.name ?? "" };
        const type = entry.type ?? entry.file?.type ?? "";
        if (type) item.type = type;
        const size = typeof entry.size === "number"
            ? entry.size
            : (typeof entry.file?.size === "number" ? entry.file.size : undefined);
        if (size !== undefined) item.size = size;
        out.push(item);
    }
    return out;
}

function settlePickedFiles(offered) {
    for (const { id } of offered) {
        if (pickedFiles.get(id)?.claimed === false) pickedFiles.delete(id);
    }
}

export function openFilePicker(h, id, kind, multiple, filtersJson, fileName, title = "") {
    const document = handleDoc(h);
    h.cancelFilePicker?.();
    let filters = [];
    try { filters = JSON.parse(filtersJson || "[]"); } catch { filters = []; }
    const sendDeferred = (event, after) => {
        queueMicrotask(() => {
            if (h.disposed) { after?.(); return; }
            h.send(event, after);
        });
    };
    if (kind === "save") {
        const suggestedName = String(fileName || "").trim() || "download";
        if (typeof globalThis.showSaveFilePicker === "function") {
            const opts = { suggestedName };
            const types = formatFsaTypes(filters);
            if (types.length) opts.types = types;
            let cancelled = false;
            h.cancelFilePicker = () => { cancelled = true; h.cancelFilePicker = null; };
            let promise;
            try {
                promise = globalThis.showSaveFilePicker(opts);
            } catch (err) {
                h.cancelFilePicker = null;
                sendDeferred({ kind: "file_dialog", id, error: String(err?.message || err || "save file picker failed") });
                return;
            }
            Promise.resolve(promise).then((handle) => {
                h.cancelFilePicker = null;
                if (cancelled || h.disposed) return;
                const name = handle?.name || suggestedName;
                const offered = offerPickedFiles([{ kind: "save-fsa", handle, name }]);
                h.send({ kind: "file_dialog", id, files: offered }, () => settlePickedFiles(offered));
            }, (err) => {
                h.cancelFilePicker = null;
                if (cancelled || h.disposed) return;
                if (err?.name === "AbortError") {
                    h.send({ kind: "file_dialog", id, cancel: true });
                } else {
                    h.send({ kind: "file_dialog", id, error: String(err?.message || err || "save file picker failed") });
                }
            });
            return;
        }
        const offered = offerPickedFiles([{ kind: "save-download", name: suggestedName }]);
        sendDeferred({ kind: "file_dialog", id, files: offered }, () => settlePickedFiles(offered));
        return;
    }
    if (typeof document?.createElement !== "function") {
        sendDeferred({ kind: "file_dialog", id, error: "file picker is unavailable in this browser environment" });
        return;
    }
    const input = document.createElement("input");
    input.type = "file";
    input.multiple = !!multiple;
    const label = String(title ?? "").trim() || (multiple ? "Choose files" : "Choose file");
    input.setAttribute("aria-label", label);
    const accept = formatPickerAccept(filters);
    if (accept) input.accept = accept;
    input.style.cssText = "position:fixed;left:-9999px;top:-9999px;width:1px;height:1px;opacity:0;pointer-events:none;";
    document.body?.append?.(input);
    let settled = false;
    const cleanup = () => {
        input.removeEventListener?.("change", onChange);
        input.removeEventListener?.("cancel", finishCancel);
        input.remove?.();
        if (h.cancelFilePicker === abort) h.cancelFilePicker = null;
    };
    const abort = () => {
        settled = true;
        cleanup();
    };
    const finishCancel = () => {
        if (settled) return;
        settled = true;
        cleanup();
        if (!h.disposed) h.send({ kind: "file_dialog", id, cancel: true });
    };
    const onChange = () => {
        if (settled) return;
        settled = true;
        const list = [...(input.files ?? [])];
        cleanup();
        if (!list.length) {
            if (!h.disposed) h.send({ kind: "file_dialog", id, cancel: true });
            return;
        }
        const offered = offerPickedFiles(list.map(file => ({ kind: "read", file, name: file.name ?? "" })));
        if (!h.disposed) h.send({ kind: "file_dialog", id, files: offered }, () => settlePickedFiles(offered));
        else settlePickedFiles(offered);
    };
    // Wait for the input's own `change` or `cancel` event (Chrome 113+, Firefox 91+, Safari 16.4+)
    // instead of a window `focus` timer: focus can return well before `change` arrives while a
    // dialog fades out, the main thread is busy, or a cloud/network file is being prepared.
    input.addEventListener("change", onChange);
    input.addEventListener("cancel", finishCancel);
    h.cancelFilePicker = abort;
    try {
        input.click();
    } catch (err) {
        settled = true;
        cleanup();
        sendDeferred({ kind: "file_dialog", id, error: String(err?.message || err || "failed to open file picker") });
    }
}

export function claimPickedFile(id) {
    const entry = pickedFiles.get(id);
    if (!entry || entry.claimed) return false;
    entry.claimed = true;
    return true;
}

export function pickedFile(id) {
    const entry = pickedFiles.get(id);
    return entry?.file ?? entry?.handle;
}

export function releasePickedFile(id) {
    pickedFiles.delete(id);
}

export async function readPickedFile(id) {
    const entry = pickedFiles.get(id);
    if (!entry) return undefined;
    if (entry.kind === "read" && entry.file) {
        return new Uint8Array(await entry.file.arrayBuffer());
    }
    if (entry.kind === "save-fsa" && entry.handle) {
        const file = await entry.handle.getFile();
        return new Uint8Array(await file.arrayBuffer());
    }
    throw new Error("this browser file handle is write-only");
}

export async function readPickedFileRange(id, start, end) {
    const entry = pickedFiles.get(id);
    if (!entry) return undefined;
    let file;
    if (entry.kind === "read" && entry.file) {
        file = entry.file;
    } else if (entry.kind === "save-fsa" && entry.handle) {
        file = await entry.handle.getFile();
    } else {
        throw new Error("this browser file handle is write-only");
    }
    if (!Number.isSafeInteger(start) || !Number.isSafeInteger(end) || start < 0 || end < start) {
        throw new RangeError("byte range must use non-negative safe integers with start <= end");
    }
    if (start === end) {
        return new Uint8Array(0);
    }
    if (typeof file.size === "number" && start >= file.size) {
        return new Uint8Array(0);
    }
    const slice = file.slice(start, end);
    return new Uint8Array(await slice.arrayBuffer());
}

export async function writePickedFile(id, bytes) {
    const entry = pickedFiles.get(id);
    if (!entry) throw new Error("browser file handle is no longer available");
    if (entry.kind === "save-fsa" && entry.handle) {
        const writable = await entry.handle.createWritable();
        try {
            await writable.write(bytes);
            await writable.close();
        } catch (err) {
            try { await writable.abort?.(); } catch {}
            throw err;
        }
        return;
    }
    if (entry.kind === "save-download") {
        const blob = new Blob([bytes]);
        const url = URL.createObjectURL(blob);
        const a = document.createElement("a");
        a.href = url;
        a.download = entry.name || "download";
        a.style.cssText = "position:fixed;left:-9999px;top:-9999px;opacity:0;";
        document.body?.append?.(a);
        try { a.click(); } finally { a.remove?.(); }
        setTimeout(() => URL.revokeObjectURL(url), 1000);
        return;
    }
    throw new Error("browser <input type=\"file\"> handles are read-only");
}
export function destroy(h) {
    const document = handleDoc(h);
    const cafHost = cafHostOf(handleWin(h));
    syncKeepAwake(h, false);
    syncInhibitShortcuts(h, false);
    h.cancelFilePicker?.();
    exitPointerLock(h);
    closeMenu(h, false);
    h.disposed = true;
    h.image = undefined;
    h.fileDragActive = false;
    h.dropEffect = '';
    h.dropClaimed = false;
    clearTimeout(h.staticTimer);
    resetAutoscrollState(h);
    h.clearAllPointerEndTimers?.();
    h.pressedPointers?.clear();
    h.ctCapturedPointers?.clear();
    h.ctCapturedTouches?.clear();
    h.ctSuppressHostClickUntil = 0;
    h.ctRects = null;
    h.ctCapture = false;
    if (h.clickThroughEmpty && h.canvas?.style) h.canvas.style.pointerEvents = h.clickThroughBefore ?? '';
    h.priorHostFocus = null;
    h.runeFocused = false;
    h.pendingHostTabDir = null;
    if (h.pendingHostTabTimer) { clearTimeout(h.pendingHostTabTimer); h.pendingHostTabTimer = 0; }
    restoreBridgeSubtreesAfterTabExit(h);
    h.tabExiting = false;
    h.suppressTabEnter = false;
    h.cancelReconcile?.();
    cancelViewportRealign(h);
    h.realignExhausted = false;
    h.viewportDisplaced = false;
    cancelTouchHoldConfirm(h);
    if (h.touchHandles) {
        h.touchHandles.drag = null;
        h.touchHandles.root?.remove?.();
        h.touchHandles = null;
    }
    disarmLink(h);
    disarmMenu(h);
    h.pendingLinkDrag = null;
    h.a11yTouchId = null;
    h.touchHead = 0;
    h.touchLen = 0;
    h.pointerMoveTelemetry.length = 0;
    h.lastPointerTelemetry = null;
    for (const entry of h.wheelMetaQueue) {
        entry.reached = true;
        clearWheelMetaEntry(entry);
    }
    h.wheelMetaQueue.length = 0;
    h.forwardedWheelSource = null;
    h.activeTouchId = null;
    h.activeTouchIds?.clear();
    h.activePointerIds?.clear();
    h.clearGestureTimer?.();
    h.gesture = { kind: 'idle' };
    h.gestureQueue.length = 0;
    h.syntheticGestureWheel = false;
    cancelA11y(h);
    for (const remove of h.listeners) remove();
    h.password.value = ''; h.input.value = ''; h.textarea.value = ''; h.value = ''; h.domValue = ''; h.crlfs = null; h.copyText = ''; h.fieldCopyText = null; h.clamped = false; h.selection = null; h.enterKeyHint = ''; h.autocapitalize = ''; h.autocorrect = ''; h.imeSoftReset = false; h.imeNeedsDomReset = false; clearImeHardReset(h); h.focusingField = false; h.compositionPending = false; h.compositionJustEnded = false; clearPreeditState(h); h.peerKey = ''; h.peerSecure = false;
    h.a11yNodes.clear();
    h.a11yMasked.clear();
    h.a11yByPath.clear();
    h.a11yCalibrated.clear();
    h.measureCache?.clear();
    h.measureCache = null;
    h.measureCtx = undefined;
    h.mirrorSel = false;
    h.scrollEls.clear();
    if (h.keyboardShiftY) {
        h.keyboardShiftY = 0;
        const sibling = h.canvas.previousElementSibling;
        if (sibling?.hasAttribute?.('data-rune-cpu') && !sibling?.hasAttribute?.('data-rune-canvas')) sibling.style.transform = '';
        h.canvas.style.transform = '';
    }
    h.canvasObserver?.disconnect();
    h.canvasObserver = null;
    if (h.live) {
        for (const el of [h.live.polite, h.live.assertive]) {
            if (!el) continue;
            el._liveSeq = (el._liveSeq || 0) + 1;
            el._liveScheduled = false;
            if (el._liveRaf && typeof cafHost.cancelAnimationFrame === 'function') cafHost.cancelAnimationFrame(el._liveRaf);
            el._liveRaf = 0;
            if (Array.isArray(el._livePending)) el._livePending.length = 0;
            el.remove();
        }
        h.live = null;
    }
    if (h.pick) {
        h.pick.remove();
        h.pick = null;
    }
    if (h.pickStyle) {
        h.pickStyle.remove();
        h.pickStyle = null;
    }
    if (h.a11yStyle) {
        h.a11yStyle.remove();
        h.a11yStyle = null;
    }
    syncFocusOwnership(h, null);
    clearMirrorFocusTarget(h);
    h.focusActive = false;
    h.focusSemSig = '';
    h.focusOwner = null;
    h.focusFieldKey = '';
    h.focusLastJson = null;
    h.focusLastPath = '';
    if (h.focusProxies) {
        for (const p of h.focusProxies) p.remove();
        h.focusProxies = null;
    }
    if (h.focusRow) {
        h.focusRow.remove();
        h.focusRow = null;
    }
    if (h.focusContainer) {
        h.focusContainer.remove();
        h.focusContainer = null;
    }
    h.canvas.removeAttribute('aria-activedescendant');
    h.textarea.removeAttribute('aria-activedescendant');
    h.input.removeAttribute('aria-activedescendant');
    if (h.addedRole) {
        h.canvas.removeAttribute('role');
        h.addedRole = false;
    }
    if (h.addedAriaLabel) {
        h.canvas.removeAttribute('aria-label');
        h.addedAriaLabel = false;
    }
    if (h.docLangSaved && typeof document !== 'undefined' && document?.documentElement) {
        if (h.docLangBefore !== null) document.documentElement.setAttribute('lang', h.docLangBefore);
        else document.documentElement.removeAttribute('lang');
        h.docLangSaved = false;
        h.docLangBefore = null;
        h.docLangFallback = null;
    }
    detachNativeViews(h);
    unregisterNativeViewBridge(h);
    h.webImageNodes.clear();
    h.webImages?.remove();
    h.webImages = null;
    h.a11y.remove();
    h.band?.remove();
    h.password.remove(); h.input.remove(); h.form.remove(); h.textarea.remove();
}
