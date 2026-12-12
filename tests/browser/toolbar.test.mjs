// Browser checks for the injected toolbar, run against the demo app.
//
//   cargo build --bin rust-debugbar
//   cd tests/browser && npm install && npm test
//
// The demo page is served with a strict Content-Security-Policy
// (script-src 'self'; style-src 'self'). The checks:
//
//   a. Every frame recorded while the page loads that shows the bar already
//      has the status and path in it: there is no empty bar frame.
//   b. Cumulative layout shift of the host page is 0.
//   c. Host text elements have the same position, size, font and colour
//      with JavaScript off (no toolbar) and on (toolbar).
//   d. No Content-Security-Policy violation.
//   e. On the next visit toolbar.js comes from the cache, with no request
//      to the server.
//   f. A minimized bar comes back minimized after a refresh, without a
//      frame of the full bar.
//
// Environment: CHROME_PATH (browser binary), DEMO_BIN (demo binary, default
// target/debug/rust-debugbar), BASE_URL (use a server that is already
// running instead of starting the demo), FRAMES_DIR (keep the screencast).

import { spawn } from 'node:child_process';
import { existsSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import puppeteer from 'puppeteer-core';

const here = dirname(fileURLToPath(import.meta.url));
const repo = resolve(here, '..', '..');
const VIEWPORT = { width: 1280, height: 720, deviceScaleFactor: 1 };
const PORT = 3000 + Math.floor(Math.random() * 2000) + 7000;

const results = [];
const check = (name, ok, detail) => {
  results.push({ name, ok, detail });
  console.log(`${ok ? 'PASS' : 'FAIL'}  ${name}${detail ? `\n      ${detail}` : ''}`);
};
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

function chromePath() {
  const candidates = [
    process.env.CHROME_PATH,
    'C:/Program Files/Google/Chrome/Application/chrome.exe',
    'C:/Program Files (x86)/Google/Chrome/Application/chrome.exe',
    '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome',
    '/usr/bin/google-chrome',
    '/usr/bin/chromium',
    '/usr/bin/chromium-browser',
  ].filter(Boolean);
  const found = candidates.find((p) => existsSync(p));
  if (!found) throw new Error('No Chrome found; set CHROME_PATH');
  return found;
}

async function startDemo() {
  if (process.env.BASE_URL) return { base: process.env.BASE_URL.replace(/\/$/, ''), stop: () => {} };
  const exe = process.platform === 'win32' ? '.exe' : '';
  const bin = process.env.DEMO_BIN || join(repo, 'target', 'debug', `rust-debugbar${exe}`);
  if (!existsSync(bin)) throw new Error(`${bin} not found; run cargo build --bin rust-debugbar first`);
  const addr = `127.0.0.1:${PORT}`;
  const child = spawn(bin, [], { env: { ...process.env, BIND_ADDR: addr, RUST_LOG: 'warn' }, stdio: 'ignore' });
  const base = `http://${addr}`;
  for (let i = 0; i < 100; i++) {
    try { if ((await fetch(base + '/')).ok) return { base, stop: () => child.kill() }; } catch { /* not up yet */ }
    await sleep(100);
  }
  child.kill();
  throw new Error('demo did not start');
}

// Runs in the page before any of its scripts: records every animation
// frame for the first seconds, CSP violations and layout shifts.
function instrument() {
  window.__t = { frames: [], csp: [], cls: 0, shifts: [] };
  addEventListener('securitypolicyviolation', (e) => {
    window.__t.csp.push(`${e.violatedDirective} blocked ${e.blockedURI || 'inline'} (${e.sourceFile}:${e.lineNumber})`);
  });
  new PerformanceObserver((list) => {
    for (const e of list.getEntries()) { window.__t.cls += e.value; window.__t.shifts.push(e.value); }
  }).observe({ type: 'layout-shift', buffered: true });
  const sample = () => {
    const host = document.getElementById('rust-debugbar');
    const bar = host?.shadowRoot?.querySelector('.bar');
    if (!bar) return { present: false };
    const r = bar.getBoundingClientRect();
    const info = bar.querySelector('.info');
    const full = bar.querySelector('.full');
    return {
      present: true,
      minimized: bar.classList.contains('min'),
      fullVisible: !!full && !full.hidden,
      info: info ? info.textContent.trim() : '',
      styled: getComputedStyle(bar).position === 'fixed',
      rect: [Math.round(r.left), Math.round(r.top), Math.round(r.width), Math.round(r.height)],
    };
  };
  // The bar must be complete at the moment it enters the document.
  new MutationObserver((records) => {
    for (const m of records) for (const n of m.addedNodes) {
      if (n.id === 'rust-debugbar') window.__t.attached = sample();
    }
  }).observe(document, { childList: true, subtree: true });
  const t0 = performance.now();
  const tick = () => {
    window.__t.frames.push({ at: Math.round(performance.now() - t0), ...sample() });
    if (performance.now() - t0 < 2500) requestAnimationFrame(tick);
  };
  requestAnimationFrame(tick);
}

// Screencast frames are decoded in a helper tab: per frame, where the bar's
// orange top border is, whether it spans the viewport, and whether the
// summary area right of the brand mark has any text pixels.
async function analyzeFrames(browser, frames) {
  if (!frames.length) return [];
  const page = await browser.newPage();
  const out = await page.evaluate(async (frames) => {
    const res = [];
    for (const f of frames) {
      const img = new Image();
      img.src = `data:image/jpeg;base64,${f.data}`;
      await img.decode();
      const c = new OffscreenCanvas(img.width, img.height);
      const g = c.getContext('2d');
      g.drawImage(img, 0, 0);
      const { data, width, height } = g.getImageData(0, 0, img.width, img.height);
      const px = (x, y) => { const i = (y * width + x) * 4; return [data[i], data[i + 1], data[i + 2]]; };
      const orange = ([r, gr, b]) => r > 200 && gr > 50 && gr < 120 && b < 70;
      let top = -1; let span = 0;
      for (let y = height - 1; y > height - 120 && top < 0; y--) {
        let n = 0; let first = -1; let last = -1;
        for (let x = 0; x < width; x += 2) if (orange(px(x, y))) { n++; if (first < 0) first = x; last = x; }
        if (n > 20) { top = y; span = last - first; }
      }
      let text = 0;
      if (top >= 0 && span > width * 0.8) {
        for (let y = top + 8; y < Math.min(height, top + 28); y++) {
          for (let x = 34; x < 220; x++) { const [r, gr, b] = px(x, y); if (r + gr + b > 300) text++; }
        }
      }
      res.push({ ts: f.ts, bar: top >= 0, full: span > width * 0.8, text });
    }
    return res;
  }, frames);
  await page.close();
  return out;
}

async function recordLoad(page, url, { reload = false } = {}) {
  const cdp = await page.createCDPSession();
  const frames = [];
  cdp.on('Page.screencastFrame', async (f) => {
    frames.push({ data: f.data, ts: f.metadata.timestamp });
    try { await cdp.send('Page.screencastFrameAck', { sessionId: f.sessionId }); } catch { /* closed */ }
  });
  await cdp.send('Page.startScreencast', { format: 'jpeg', quality: 90, everyNthFrame: 1 });
  if (reload) await page.reload({ waitUntil: 'load' }); else await page.goto(url, { waitUntil: 'load' });
  await sleep(2700);
  await cdp.send('Page.stopScreencast');
  await cdp.detach();
  const t = await page.evaluate(() => window.__t);
  return { t, frames };
}

async function textBoxes(page) {
  // CDP DOM and CSS domains work with JavaScript disabled too.
  const cdp = await page.createCDPSession();
  await cdp.send('DOM.enable');
  await cdp.send('CSS.enable');
  const { root } = await cdp.send('DOM.getDocument', { depth: -1 });
  const { nodeIds } = await cdp.send('DOM.querySelectorAll', { nodeId: root.nodeId, selector: 'body *:not(script):not(#rust-debugbar)' });
  const boxes = [];
  for (const nodeId of nodeIds) {
    const { node } = await cdp.send('DOM.describeNode', { nodeId });
    const { model } = await cdp.send('DOM.getBoxModel', { nodeId }).catch(() => ({ model: null }));
    const { computedStyle } = await cdp.send('CSS.getComputedStyleForNode', { nodeId });
    const style = Object.fromEntries(computedStyle
      .filter((p) => ['font-family', 'font-size', 'font-weight', 'line-height', 'color', 'background-color', 'margin-top', 'padding-top'].includes(p.name))
      .map((p) => [p.name, p.value]));
    boxes.push({ tag: node.localName, box: model ? model.border.join(',') : null, style: JSON.stringify(style) });
  }
  const { result } = await cdp.send('Runtime.evaluate', { expression: 'document.body.scrollHeight + "x" + document.body.scrollWidth' }).catch(() => ({ result: {} }));
  await cdp.detach();
  return { boxes, size: result.value };
}

async function main() {
  const demo = await startDemo();
  const profile = mkdtempSync(join(tmpdir(), 'debugbar-chrome-'));
  const browser = await puppeteer.launch({
    executablePath: chromePath(),
    headless: true,
    userDataDir: profile,
    defaultViewport: VIEWPORT,
    // CI containers often cannot start Chrome's sandbox.
    args: ['--no-first-run', '--no-default-browser-check', '--disable-extensions', '--hide-scrollbars', ...(process.env.CI ? ['--no-sandbox'] : [])],
  });
  const url = `${demo.base}/`;

  try {
    const page = await browser.newPage();
    await page.evaluateOnNewDocument(instrument);
    const consoleCsp = [];
    page.on('console', (m) => { if (/Content Security Policy/i.test(m.text())) consoleCsp.push(m.text()); });
    page.on('pageerror', (e) => { if (/Content Security Policy/i.test(String(e))) consoleCsp.push(String(e)); });

    // ------------------------------------------------- first visit (a, b, d)
    const first = await recordLoad(page, url);
    const { t } = first;
    const shown = t.frames.filter((f) => f.present);
    const firstShown = shown[0];
    const hasSummary = (f) => /^200\b/.test(f.info) && f.info.includes('GET /');
    check('a. bar is complete when it is attached to the page',
      !!t.attached && hasSummary(t.attached) && t.attached.styled,
      `attached: ${JSON.stringify(t.attached)}`);
    check('a. first animation frame with the bar shows status and path',
      !!firstShown && hasSummary(firstShown),
      `first: ${JSON.stringify(firstShown)}; frames sampled: ${t.frames.length}, with bar: ${shown.length}`);
    const emptyFrames = shown.filter((f) => !hasSummary(f) || !f.styled);
    check('a. no animation frame shows an empty or unstyled bar', emptyFrames.length === 0,
      emptyFrames.length ? JSON.stringify(emptyFrames.slice(0, 3)) : `${shown.length} frames checked`);
    const sizes = new Set(shown.map((f) => f.rect.join(',')));
    check('a. bar keeps one position and size while the page loads', sizes.size === 1, [...sizes].join(' | '));

    const decoded = await analyzeFrames(browser, first.frames);
    const barFrames = decoded.filter((f) => f.bar);
    const blank = barFrames.filter((f) => f.full && f.text < 15);
    check('a. screencast: every captured frame with the bar has summary text', barFrames.length > 0 && blank.length === 0,
      `screencast frames: ${decoded.length}, with bar: ${barFrames.length}, blank bar: ${blank.length}`);
    if (process.env.FRAMES_DIR) {
      mkdirSync(process.env.FRAMES_DIR, { recursive: true });
      first.frames.forEach((f, i) => writeFileSync(join(process.env.FRAMES_DIR, `load-${String(i).padStart(3, '0')}.jpg`), Buffer.from(f.data, 'base64')));
    }

    check('b. cumulative layout shift of the host page is 0', t.cls === 0, `CLS ${t.cls} from ${t.shifts.length} shifts`);

    // Badges change as AJAX calls come in; the bar must not move or resize.
    const before = await page.evaluate(() => { const r = document.getElementById('rust-debugbar').shadowRoot.querySelector('.bar').getBoundingClientRect(); return [r.left, r.top, r.width, r.height].join(','); });
    await page.evaluate(async () => { for (let i = 0; i < 5; i++) await fetch('/api/users'); await new Promise((r) => setTimeout(r, 300)); });
    const after = await page.evaluate(() => { const r = document.getElementById('rust-debugbar').shadowRoot.querySelector('.bar').getBoundingClientRect(); return [r.left, r.top, r.width, r.height].join(','); });
    check('a. bar size is unchanged after AJAX calls update it', before === after, `${before} -> ${after}`);

    // Opening a panel loads the record and draws it under the CSP.
    await page.evaluate(() => document.getElementById('rust-debugbar').shadowRoot.querySelector('[data-tab="timeline"]').click());
    await page.waitForFunction(() => document.getElementById('rust-debugbar').shadowRoot.querySelector('.panel table'), { timeout: 5000 });
    const seg = await page.evaluate(() => { const s = document.getElementById('rust-debugbar').shadowRoot.querySelector('.seg'); return s ? s.style.width : null; });
    check('panel opens and timeline segments are placed without inline style attributes', !!seg && seg.endsWith('%'), `first segment width: ${seg}`);
    await page.evaluate(() => document.getElementById('rust-debugbar').shadowRoot.querySelector('[data-tab="timeline"]').click());

    const violations = [...(await page.evaluate(() => window.__t.csp)), ...first.t.csp];
    check('d. no Content-Security-Policy violation', violations.length === 0 && consoleCsp.length === 0,
      [...new Set([...violations, ...consoleCsp])].join(' | ') || 'none');
    const cspHeader = (await page.goto(url, { waitUntil: 'load' })).headers()['content-security-policy'];
    check('d. demo page is served with the strict policy', /script-src 'self'(;|$)/.test(cspHeader) && /style-src 'self'(;|$)/.test(cspHeader), cspHeader);

    // ------------------------------------------------------ cache (e)
    const cdp = await page.createCDPSession();
    await cdp.send('Network.enable');
    const seen = new Map();
    cdp.on('Network.requestWillBeSent', (e) => { if (e.request.url.includes('/assets/toolbar.js')) seen.set(e.requestId, { url: e.request.url }); });
    cdp.on('Network.requestServedFromCache', (e) => { if (seen.has(e.requestId)) seen.get(e.requestId).memoryOrDisk = true; });
    cdp.on('Network.responseReceived', (e) => {
      if (!seen.has(e.requestId)) return;
      Object.assign(seen.get(e.requestId), { status: e.response.status, fromDisk: e.response.fromDiskCache, fromPrefetch: e.response.fromPrefetchCache, fromMemory: e.response.fromMemoryCache, cache: e.response.headers['cache-control'] || e.response.headers['Cache-Control'] });
    });
    await page.reload({ waitUntil: 'load' });
    await sleep(300);
    const onReload = [...seen.values()];
    seen.clear();
    await page.goto(url, { waitUntil: 'load' });
    await sleep(300);
    const onVisit = [...seen.values()];
    await cdp.detach();
    const cached = (list) => list.length > 0 && list.every((r) => r.status === 200 && (r.fromDisk || r.fromMemory || r.memoryOrDisk));
    check('e. refresh: toolbar.js comes from the cache without revalidation', cached(onReload), JSON.stringify(onReload));
    check('e. next visit: toolbar.js comes from the cache without revalidation', cached(onVisit), JSON.stringify(onVisit));

    // -------------------------------------------- JS off vs on (c)
    const ctxOff = await browser.createBrowserContext();
    const off = await ctxOff.newPage();
    await off.setJavaScriptEnabled(false);
    await off.goto(url, { waitUntil: 'load' });
    const noJs = await textBoxes(off);
    await ctxOff.close();
    const on = await browser.newPage();
    await on.goto(url, { waitUntil: 'load' });
    await on.waitForFunction(() => document.getElementById('rust-debugbar')?.shadowRoot?.querySelector('.info')?.textContent.trim());
    await sleep(500);
    const withJs = await textBoxes(on);
    const diffs = [];
    if (noJs.boxes.length !== withJs.boxes.length) diffs.push(`element count ${noJs.boxes.length} vs ${withJs.boxes.length}`);
    noJs.boxes.forEach((b, i) => {
      const o = withJs.boxes[i];
      if (!o || o.tag !== b.tag || o.box !== b.box || o.style !== b.style) diffs.push(`${b.tag}: ${b.box} ${b.style} vs ${o?.tag}: ${o?.box} ${o?.style}`);
    });
    check('c. host elements keep position, size, font and colour with the toolbar', diffs.length === 0 && noJs.boxes.length > 5,
      diffs.length ? diffs.slice(0, 3).join(' | ') : `${noJs.boxes.length} elements compared`);
    await on.close();

    // --------------------------------------------------- minimized (f)
    await page.evaluate(() => document.getElementById('rust-debugbar').shadowRoot.querySelector('.x[data-act="minimize"]').click());
    await sleep(200);
    const mini = await recordLoad(page, url, { reload: true });
    const miniShown = mini.t.frames.filter((f) => f.present);
    check('f. minimized bar is attached already minimized', !!mini.t.attached && mini.t.attached.minimized && !mini.t.attached.fullVisible,
      JSON.stringify(mini.t.attached));
    const big = miniShown.filter((f) => !f.minimized || f.fullVisible);
    check('f. no frame shows the full bar after a refresh in minimized mode', miniShown.length > 0 && big.length === 0,
      `${miniShown.length} frames, full-bar frames: ${big.length}`);
    const miniSizes = new Set(miniShown.map((f) => f.rect.join(',')));
    check('f. minimized bar keeps one size', miniSizes.size === 1, [...miniSizes].join(' | '));
    const miniDecoded = await analyzeFrames(browser, mini.frames);
    const fullInMini = miniDecoded.filter((f) => f.full);
    check('f. screencast: no captured frame shows the full-width bar', fullInMini.length === 0,
      `screencast frames: ${miniDecoded.length}, full-width bar: ${fullInMini.length}`);
    check('b. CLS is 0 with the minimized bar too', mini.t.cls === 0, `CLS ${mini.t.cls}`);
    await page.evaluate(() => localStorage.removeItem('rust-debugbar:state'));
  } finally {
    await browser.close();
    demo.stop();
    try { rmSync(profile, { recursive: true, force: true }); } catch { /* still locked on Windows */ }
  }

  const failed = results.filter((r) => !r.ok);
  console.log(`\n${results.length - failed.length} passed, ${failed.length} failed`);
  process.exitCode = failed.length ? 1 : 0;
}

main().catch((e) => { console.error(e); process.exitCode = 1; });
