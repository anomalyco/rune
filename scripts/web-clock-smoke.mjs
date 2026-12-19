// A page's fake clock drives Rune's frames, even one installed after the app started
// (Playwright's `clock.install`): with the clock paused, a touch fling's momentum waits for
// `runFor` instead of finishing in real time. Chromium only (touch comes from CDP).
import assert from 'node:assert/strict';

export async function clockSmoke(browser, url) {
    // Its own context: Playwright's clock belongs to a context, and would pause the other pages.
    const context = await browser.newContext({ viewport: { width: 390, height: 760 }, deviceScaleFactor: 3, hasTouch: true, isMobile: true });
    const page = await context.newPage();
    const pageErrors = [];
    page.on('pageerror', error => pageErrors.push(error.message));
    try {
        await page.addInitScript((forceGpuFirst) => {
            if (forceGpuFirst) window.RUNE_CPU_FIRST = 'off';
            window.__submits = 0;
            const submit = GPUQueue.prototype.submit;
            GPUQueue.prototype.submit = function (...args) { window.__submits++; return submit.apply(this, args); };
        }, process.platform === 'linux');
        await page.goto(url);
        await page.waitForFunction(() => window.__submits > 0, { timeout: 30000 });
        await page.waitForTimeout(1000);
        await page.clock.install();
        await page.clock.pauseAt(await page.evaluate(() => Date.now() + 1000));
        const cdp = await context.newCDPSession(page);
        const touch = (type, y) => cdp.send('Input.dispatchTouchEvent', { type, touchPoints: type === 'touchEnd' ? [] : [{ x: 180, y }] });
        await touch('touchStart', 180);
        for (let i = 1; i <= 10; i++) {
            await touch('touchMove', 180 + 30 * i);
            await page.clock.runFor(16);
        }
        await touch('touchEnd', 480);
        await page.clock.runFor(16);
        // Two seconds of real time with the page clock paused: the fling must not move on, and any
        // pre-`clock.install()` browser timers replaced after `touchStart` must have been cancelled
        // against the original `clearTimeout` rather than firing into a dropped closure.
        await page.waitForTimeout(2000);
        await page.clock.runFor(16);
        const a = await page.screenshot();
        await page.clock.runFor(32);
        assert.ok(!a.equals(await page.screenshot()), 'momentum follows the paused page clock, not real time');
        await page.clock.runFor(5000);
        const settled = await page.screenshot();
        await page.clock.runFor(100);
        assert.ok(settled.equals(await page.screenshot()), 'momentum settles as the page clock runs');
        assert.deepEqual(pageErrors, [], 'no pageerror during touch-fling page clock smoke');
    } finally {
        await context.close();
    }
}

// Installing Playwright's clock after CPU-first boot and clicking triggers a `ControlFlow::WaitUntil`
// timer replacement whose fake-clock ID exceeds `i32::MAX` (`1_000_000_000_000+`). Advancing past
// the 2 s rest deadline must complete without rejecting or emitting a `pageerror`.
export async function cpuClickClockSmoke(browser, url) {
    const context = await browser.newContext({ viewport: { width: 390, height: 760 } });
    const page = await context.newPage();
    const pageErrors = [];
    page.on('pageerror', error => pageErrors.push(error.message));
    try {
        await page.addInitScript(() => {
            window.RUNE_CPU_FIRST = 'only';
            window.__runeCpuFrames = [];
        });
        await page.goto(url);
        await page.waitForFunction(() => window.__runeCpuFrames.length > 0, { timeout: 30000 });
        await page.clock.install();
        await page.mouse.click(180, 180);
        await page.clock.runFor(5000);
        await page.waitForTimeout(100);
        assert.deepEqual(pageErrors, [], 'no pageerror after CPU-first click and clock.runFor(5000)');
    } finally {
        await context.close();
    }
}
