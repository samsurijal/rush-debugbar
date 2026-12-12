/*
 * Rust Debugbar toolbar and browser agent.
 *
 * Injected by the capture middleware into HTML responses. Its <script> tag
 * carries the request id, the access key and the request summary, so the
 * summary row is drawn on first paint without a network round trip. The
 * full record is fetched only when a panel is opened or another request is
 * picked. The script also tracks fetch/XHR calls made by the page and
 * reports JavaScript errors and page timing to the server.
 *
 * It works under a strict Content-Security-Policy (script-src 'self';
 * style-src 'self'): styles go in a constructed stylesheet and nothing uses
 * inline style attributes.
 *
 * Form values, cookies and storage are never read.
 */
(() => {
  'use strict';
  const script = document.currentScript;
  if (!script || window.__rustDebugbar) return;
  window.__rustDebugbar = true;

  const data = script.dataset;
  const base = data.debugbarBase || '/__debugbar';
  const pageId = data.debugbarId;
  const pageKey = data.debugbarKey;
  if (!pageId) return;

  const num = (v) => (v == null || v === '' || Number.isNaN(Number(v)) ? null : Number(v));
  // Summary of the page request, as the middleware saw it. Older servers
  // do not send it; the bar then loads the record before showing anything.
  const pageSummary = data.debugbarStatus ? {
    status: num(data.debugbarStatus),
    method: data.debugbarMethod || 'GET',
    path: data.debugbarPath || location.pathname,
    duration: num(data.debugbarDuration),
    sql: num(data.debugbarSql) || 0,
    sqlMs: num(data.debugbarSqlMs) || 0,
    logs: num(data.debugbarLogs) || 0,
    http: num(data.debugbarHttp) || 0,
    warnings: num(data.debugbarWarnings) || 0,
    severity: data.debugbarSeverity === 'err' ? 'err' : 'warn',
    memory: num(data.debugbarMemory),
    browser: 0,
  } : null;

  const originalFetch = window.fetch.bind(window);
  const started = performance.now();
  const requests = [{ id: pageId, key: pageKey, label: 'Page', method: 'GET', url: location.pathname, summary: pageSummary }];
  const cache = new Map();
  const failed = new Map();
  let current = pageId;
  let openTab = null;
  let pageBrowserEvents = 0;

  const STORE = 'rust-debugbar:state';
  const saved = (() => { try { return JSON.parse(localStorage.getItem(STORE)) || {}; } catch { return {}; } })();
  const save = (patch) => { Object.assign(saved, patch); try { localStorage.setItem(STORE, JSON.stringify(saved)); } catch { /* ignore */ } };

  // ---------------------------------------------------------------- helpers
  const esc = (v) => String(v ?? '').replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c]));
  const ms = (v) => (v == null ? '–' : v >= 1000 ? (v / 1000).toFixed(2) + ' s' : v.toFixed(v < 10 ? 2 : 1) + ' ms');
  const bytes = (v) => (v == null ? '–' : v < 1024 ? v + ' B' : v < 1048576 ? (v / 1024).toFixed(1) + ' KB' : (v / 1048576).toFixed(1) + ' MB');
  const statusClass = (s) => (s >= 500 ? 'err' : s >= 400 ? 'warn' : 'ok');
  const own = (url) => { try { return new URL(url, location.href).pathname.startsWith(base + '/'); } catch { return false; } };
  const findKey = (id) => (requests.find((r) => r.id === id) || {}).key;

  const loading = new Map();
  function load(id) {
    if (cache.has(id)) return Promise.resolve(cache.get(id));
    if (loading.has(id)) return loading.get(id);
    const headers = {};
    const key = findKey(id);
    if (key) headers['x-debugbar-key'] = key;
    const p = originalFetch(`${base}/requests/${encodeURIComponent(id)}`, { headers, credentials: 'same-origin' })
      .then((res) => { if (!res.ok) throw new Error(`HTTP ${res.status}`); return res.json(); })
      .then((record) => { cache.set(id, record); failed.delete(id); return record; })
      .finally(() => loading.delete(id));
    loading.set(id, p);
    return p;
  }

  function send(kind, label, extra = {}) {
    const headers = { 'content-type': 'application/json', 'x-debugbar-request-id': pageId };
    if (pageKey) headers['x-debugbar-key'] = pageKey;
    const body = JSON.stringify({ kind, label: String(label).slice(0, 300), at_ms: performance.now() - started, ...extra });
    originalFetch(`${base}/events`, { method: 'POST', headers, body, keepalive: true, credentials: 'same-origin' })
      .then((res) => {
        if (!res.ok) return;
        pageBrowserEvents++;
        cache.delete(pageId);
        if (current === pageId) render();
      })
      .catch(() => {});
  }

  // ------------------------------------------------------------ telemetry
  addEventListener('error', (e) => send('js_error', e.message, { detail: { file: e.filename, line: e.lineno, column: e.colno } }));
  addEventListener('unhandledrejection', (e) => send('promise_error', String(e.reason)));
  addEventListener('load', () => {
    setTimeout(() => {
      const nav = performance.getEntriesByType('navigation')[0];
      if (!nav) return;
      send('navigation', 'page load', {
        duration_ms: nav.duration,
        detail: {
          ttfb_ms: nav.responseStart - nav.requestStart,
          dom_content_loaded_ms: nav.domContentLoadedEventEnd,
          load_ms: nav.loadEventEnd,
          transfer_bytes: nav.transferSize,
        },
      });
    }, 0);
  }, { once: true });

  // --------------------------------------------------------- ajax capture
  function track(method, url, response) {
    if (own(url)) return;
    const id = response.headers.get('x-debugbar-request-id');
    if (!id) return;
    requests.push({ id, key: response.headers.get('x-debugbar-key'), method, url: String(url), status: response.status, label: 'AJAX' });
    if (requests.length > 50) requests.splice(1, 1);
    send('fetch', `${method} ${url}`, { status: response.status });
    if (saved.follow) current = id;
    render();
  }

  window.fetch = async (input, init) => {
    const url = typeof input === 'string' ? input : input instanceof URL ? input.href : input?.url;
    const method = (init?.method || input?.method || 'GET').toUpperCase();
    const response = await originalFetch(input, init);
    try { track(method, url, response); } catch { /* never break the page */ }
    return response;
  };

  const xhrOpen = XMLHttpRequest.prototype.open;
  XMLHttpRequest.prototype.open = function (method, url, ...rest) {
    this.addEventListener('loadend', () => {
      try {
        track(String(method).toUpperCase(), url, {
          status: this.status,
          headers: { get: (h) => this.getResponseHeader(h) },
        });
      } catch { /* ignore */ }
    });
    return xhrOpen.call(this, method, url, ...rest);
  };

  // ------------------------------------------------------------------- UI
  const CSS = `
    :host{all:initial}
    *{box-sizing:border-box}
    .bar{position:fixed;left:0;right:0;bottom:0;z-index:2147483647;font:12px/1.4 ui-monospace,SFMono-Regular,Menlo,Consolas,monospace;color:#e6edf3;background:#0d1117;border-top:2px solid #f74c00;box-shadow:0 -4px 16px rgba(0,0,0,.35)}
    .bar.min{left:auto;right:12px;bottom:12px;border:2px solid #f74c00;border-radius:8px}
    .row{display:flex;align-items:center;gap:2px;height:32px;padding:0 6px;overflow-x:auto;overflow-y:hidden;white-space:nowrap}
    .brand{font-weight:700;color:#f74c00;padding:0 8px;cursor:pointer;user-select:none}
    .tab{background:none;border:0;color:inherit;font:inherit;padding:0 10px;height:32px;cursor:pointer;border-radius:4px}
    .tab:hover,.tab.on{background:#21262d}
    .badge{display:inline-block;min-width:18px;padding:0 5px;margin-left:4px;border-radius:9px;background:#30363d;text-align:center}
    .ok{color:#3fb950}.warn{color:#d29922}.err{color:#f85149}
    .badge.err{background:#f85149;color:#fff}.badge.warn{background:#9e6a03;color:#fff}
    .spacer{flex:1}
    select{background:#161b22;color:inherit;border:1px solid #30363d;border-radius:4px;font:inherit;padding:2px 4px;max-width:320px}
    a{color:#58a6ff}
    .panel{height:42vh;overflow:auto;border-top:1px solid #30363d;padding:10px 12px;background:#0d1117}
    table{width:100%;border-collapse:collapse}
    th,td{text-align:left;vertical-align:top;padding:4px 8px;border-bottom:1px solid #21262d}
    th{color:#8b949e;font-weight:600;position:sticky;top:-10px;background:#0d1117}
    pre{margin:0;white-space:pre-wrap;word-break:break-word}
    .muted{color:#8b949e}
    .lanecell{width:40%}
    .lane{position:relative;height:14px;background:#161b22;border-radius:3px;min-width:200px}
    .seg{position:absolute;top:2px;height:10px;border-radius:2px;min-width:2px}
    .k-request{background:#6e7681}.k-sql,.k-sql_error{background:#a371f7}.k-http,.k-http_error{background:#58a6ff}.k-span{background:#3fb950}.k-timer{background:#d29922}.k-log{background:#8b949e}
    .warnbox{padding:6px 8px;margin-bottom:6px;border-left:3px solid #d29922;background:#1c1a12}
    .warnbox.err{border-color:#f85149;background:#1f1214}
    .x{background:none;border:0;color:#8b949e;font:inherit;cursor:pointer;padding:0 8px}
    .info,.tabs{display:inline-flex;align-items:center;gap:2px}
    .info{gap:6px;padding-right:6px}
    a.tab{display:inline-flex;align-items:center;text-decoration:none}
    [hidden]{display:none!important}`;

  const host = document.createElement('div');
  host.id = 'rust-debugbar';
  // The host takes no box of its own, so it cannot move anything on the
  // page whatever the page's CSS says about divs. Set through the CSSOM,
  // which a strict style-src allows.
  host.style.setProperty('all', 'initial', 'important');
  host.style.setProperty('display', 'contents', 'important');
  const root = host.attachShadow({ mode: 'open' });
  // A constructed stylesheet applies synchronously (no unstyled frame) and
  // is not inline style as far as CSP is concerned. Browsers without it
  // fall back to a <style> element.
  try {
    const sheet = new CSSStyleSheet();
    sheet.replaceSync(CSS);
    root.adoptedStyleSheets = [sheet];
  } catch {
    const style = document.createElement('style');
    style.textContent = CSS;
    root.appendChild(style);
  }

  const bar = document.createElement('div');
  bar.className = 'bar';
  bar.innerHTML = `
    <div class="row full">
      <span class="brand" data-act="minimize" title="Minimize">◆</span>
      <span class="info"></span>
      <span class="tabs"></span>
      <span class="spacer"></span>
      <select data-act="pick" title="Requests from this page"></select>
      <a class="tab open" target="_blank" rel="noopener">Open ↗</a>
      <button class="x" data-act="minimize" title="Minimize">_</button>
    </div>
    <div class="row mini" hidden><span class="brand" data-act="restore" title="Show debugbar">◆ Debugbar</span></div>
    <div class="panel" hidden></div>`;
  root.appendChild(bar);

  const TABS = [
    ['timeline', 'Timeline'],
    ['sql', 'Queries'],
    ['logs', 'Logs'],
    ['http', 'HTTP'],
    ['warnings', 'Warnings'],
    ['request', 'Request'],
    ['response', 'Response'],
    ['browser', 'Browser'],
  ];

  function summaryOf(r) {
    const s = r.summary || {};
    return {
      status: r.status,
      method: r.method,
      path: r.route || r.path,
      duration: r.duration_ms,
      sql: s.sql_count || 0,
      sqlMs: s.sql_ms || 0,
      logs: s.log_count || 0,
      http: s.http_count || 0,
      warnings: (r.warnings || []).length,
      severity: (r.warnings || []).some((w) => w.kind === 'panic' || w.kind === 'server_error') ? 'err' : 'warn',
      memory: r.memory ? r.memory.allocated_bytes : null,
      browser: (r.browser_events || []).length,
    };
  }

  function countFor(tab, s) {
    switch (tab) {
      case 'sql': return s.sql ? `${s.sql} · ${ms(s.sqlMs)}` : '';
      case 'logs': return s.logs || '';
      case 'http': return s.http || '';
      case 'warnings': return s.warnings || '';
      case 'browser': return s.browser || '';
      default: return '';
    }
  }

  // Each part of the bar is only written when its markup changed, so
  // tracked AJAX calls (or a page that polls) do not rebuild the bar, close
  // the request picker or reset the panel scroll.
  const ui = {
    full: bar.querySelector('.full'),
    mini: bar.querySelector('.mini'),
    info: bar.querySelector('.info'),
    tabs: bar.querySelector('.tabs'),
    pick: bar.querySelector('select'),
    open: bar.querySelector('.open'),
    panel: bar.querySelector('.panel'),
  };
  const painted = new WeakMap();
  const paint = (el, html) => {
    if (painted.get(el) === html) return false;
    painted.set(el, html);
    el.innerHTML = html;
    return true;
  };
  const show = (el, visible) => { if (el.hidden === visible) el.hidden = !visible; };

  function syncOptions() {
    const keep = new Set(requests.map((r) => r.id));
    for (const o of [...ui.pick.options]) if (!keep.has(o.value)) o.remove();
    requests.forEach((r, i) => {
      const text = `${r.label} · ${r.method} ${r.url}${r.status ? ' → ' + r.status : ''}`;
      const o = ui.pick.options[i];
      if (!o || o.value !== r.id) ui.pick.add(new Option(text, r.id), i);
      else if (o.text !== text) o.text = text;
    });
    if (ui.pick.value !== current) ui.pick.value = current;
  }

  function paintSummary(s) {
    const mem = s.memory != null ? ` <span class="muted" title="Process-wide allocations during the request">${bytes(s.memory)}</span>` : '';
    paint(ui.info, `<span class="${statusClass(s.status)}">${esc(s.status)}</span> <span>${esc(s.method)} ${esc(s.path)}</span> <span class="muted">${ms(s.duration)}</span>${mem}`);
    paint(ui.tabs, TABS.map(([key, name]) => {
      const c = countFor(key, s);
      const cls = key === 'warnings' && c ? s.severity : '';
      return `<button class="tab ${openTab === key ? 'on' : ''}" data-tab="${key}">${name}${c !== '' ? `<span class="badge ${cls}">${esc(c)}</span>` : ''}</button>`;
    }).join(''));
  }

  // Inline style attributes would break under a strict style-src, so the
  // timeline positions are set through the CSSOM after painting.
  function placeSegments() {
    for (const seg of ui.panel.querySelectorAll('.seg[data-left]')) {
      seg.style.left = seg.dataset.left + '%';
      seg.style.width = seg.dataset.width + '%';
      seg.removeAttribute('data-left');
    }
  }

  let scheduled = false;
  function render() {
    if (scheduled) return;
    scheduled = true;
    requestAnimationFrame(() => { scheduled = false; draw(); });
  }

  // Synchronous: what is known is drawn now, and a missing record is loaded
  // in the background. Until it arrives, the bar keeps what it shows, so
  // there is never an empty frame.
  function draw() {
    const minimized = !!saved.minimized;
    bar.classList.toggle('min', minimized);
    show(ui.mini, minimized);
    show(ui.full, !minimized);
    if (minimized) { show(ui.panel, false); return; }

    syncOptions();
    const href = `${base}?id=${encodeURIComponent(current)}`;
    if (ui.open.getAttribute('href') !== href) ui.open.setAttribute('href', href);

    const id = current;
    const record = cache.get(id);
    const entry = requests.find((r) => r.id === id) || {};
    let summary = record ? summaryOf(record) : entry.summary;
    if (summary && id === pageId) summary = { ...summary, browser: Math.max(summary.browser, pageBrowserEvents) };
    const error = failed.get(id);

    if (summary) paintSummary(summary);
    else if (error) { paint(ui.info, `<span class="err">Could not load request (${esc(error)})</span>`); paint(ui.tabs, ''); }

    if (!record && !error && (openTab || !summary)) {
      load(id).then(() => { if (current === id) render(); }, (e) => { failed.set(id, e.message); if (current === id) render(); });
    }

    if (!openTab) { show(ui.panel, false); return; }
    if (record) {
      if (paint(ui.panel, panel(openTab, record))) placeSegments();
    } else if (error) {
      paint(ui.panel, `<p class="err">Could not load request (${esc(error)})</p>`);
    } else if (ui.panel.hidden) {
      paint(ui.panel, '<p class="muted">Loading…</p>');
    }
    show(ui.panel, true);
  }

  function detailOf(e) { return e.detail || {}; }

  function panel(tab, r) {
    const events = r.events || [];
    switch (tab) {
      case 'timeline': {
        const total = Math.max(r.duration_ms, 0.001);
        const rows = events.filter((e) => e.duration_ms != null)
          .sort((a, b) => a.at_ms - b.at_ms)
          .map((e) => {
            const left = Math.min(100, (e.at_ms / total) * 100);
            const width = Math.max(0.3, Math.min(100 - left, (e.duration_ms / total) * 100));
            return `<tr><td class="muted">${esc(e.kind)}</td><td>${esc(e.label).slice(0, 160)}</td><td>${ms(e.duration_ms)}</td>
              <td class="lanecell"><div class="lane"><div class="seg k-${esc(e.kind)}" data-left="${left.toFixed(3)}" data-width="${width.toFixed(3)}"></div></div></td></tr>`;
          }).join('');
        return rows ? `<table><tr><th>Kind</th><th>Label</th><th>Time</th><th>Timeline (${ms(r.duration_ms)})</th></tr>${rows}</table>` : '<p class="muted">No timed events.</p>';
      }
      case 'sql': {
        const rows = events.map((e, i) => [e, i]).filter(([e]) => e.kind.startsWith('sql')).map(([e]) => {
          const d = detailOf(e);
          const cls = e.kind === 'sql_error' ? 'err' : d.slow ? 'warn' : '';
          return `<tr><td class="${cls}">${ms(e.duration_ms)}</td><td><pre>${esc(d.statement || e.label)}</pre>${d.error ? `<div class="err">${esc(d.error)}</div>` : ''}</td><td class="muted">${d.rows_returned ?? d.rows_affected ?? ''}</td></tr>`;
        }).join('');
        return rows ? `<table><tr><th>Time</th><th>Statement</th><th>Rows</th></tr>${rows}</table>` : '<p class="muted">No queries.</p>';
      }
      case 'logs': {
        const rows = events.filter((e) => e.kind === 'log').map((e) => {
          const d = detailOf(e);
          const lvl = d.level || '';
          const cls = lvl === 'ERROR' ? 'err' : lvl === 'WARN' ? 'warn' : 'muted';
          const fields = d.fields && Object.keys(d.fields).length ? ` <span class="muted">${esc(JSON.stringify(d.fields))}</span>` : '';
          return `<tr><td class="muted">${ms(e.at_ms)}</td><td class="${cls}">${esc(lvl)}</td><td class="muted">${esc(d.target || '')}</td><td><pre>${esc(e.label)}${fields}</pre></td></tr>`;
        }).join('');
        return rows ? `<table><tr><th>At</th><th>Level</th><th>Target</th><th>Message</th></tr>${rows}</table>` : '<p class="muted">No log events. Is DebugLayer installed?</p>';
      }
      case 'http': {
        const rows = events.filter((e) => e.kind.startsWith('http')).map((e) => {
          const d = detailOf(e);
          return `<tr><td class="${statusClass(e.status || 500)}">${e.status ?? 'ERR'}</td><td>${esc(d.method || '')} ${esc(d.url || e.label)}${d.error ? `<div class="err">${esc(d.error)}</div>` : ''}</td><td>${ms(e.duration_ms)}</td></tr>`;
        }).join('');
        return rows ? `<table><tr><th>Status</th><th>Request</th><th>Time</th></tr>${rows}</table>` : '<p class="muted">No outgoing HTTP calls.</p>';
      }
      case 'warnings': {
        let html = '';
        if (r.panic) {
          html += `<div class="warnbox err"><b>Panic:</b> ${esc(r.panic.message)}<br><span class="muted">${esc(r.panic.location || '')}</span>
            ${r.panic.backtrace ? `<details><summary>Backtrace</summary><pre>${esc(r.panic.backtrace)}</pre></details>` : ''}</div>`;
        }
        html += r.warnings.filter((w) => w.kind !== 'panic').map((w) => `<div class="warnbox ${w.kind === 'server_error' ? 'err' : ''}"><b>${esc(w.kind)}</b> — ${esc(w.message)}${w.sql ? `<pre class="muted">${esc(w.sql)}</pre>` : ''}</div>`).join('');
        return html || '<p class="muted">No warnings.</p>';
      }
      case 'request': return message(r.request, `<p><b>${esc(r.method)}</b> ${esc(r.uri)} <span class="muted">${esc(r.http_version)} · route ${esc(r.route || '–')} · client ${esc(r.remote_addr || '–')}</span></p>
        ${Object.keys(r.query || {}).length ? `<h4>Query</h4><pre>${esc(JSON.stringify(r.query, null, 2))}</pre>` : ''}`);
      case 'response': return message(r.response, `<p>Status <b class="${statusClass(r.status)}">${r.status}</b></p>`);
      case 'browser': {
        const rows = (r.browser_events || []).map((e) => `<tr><td class="muted">${ms(e.at_ms)}</td><td class="${e.kind.includes('error') ? 'err' : ''}">${esc(e.kind)}</td><td>${esc(e.label)}</td><td>${e.duration_ms != null ? ms(e.duration_ms) : ''}</td><td class="muted">${e.detail ? esc(JSON.stringify(e.detail)) : ''}</td></tr>`).join('');
        return rows ? `<table><tr><th>At</th><th>Kind</th><th>Label</th><th>Time</th><th>Detail</th></tr>${rows}</table>` : '<p class="muted">No browser events yet.</p>';
      }
      default: return '';
    }
  }

  function message(m, intro) {
    const headers = Object.entries(m.headers || {}).map(([k, v]) => `<tr><td class="muted">${esc(k)}</td><td>${esc(v)}</td></tr>`).join('');
    const b = m.body;
    const body = !b ? '<p class="muted">No body.</p>'
      : b.text != null ? `<pre>${esc(b.text)}</pre>${b.truncated ? '<p class="muted">… truncated</p>' : ''}`
      : `<p class="muted">${esc(b.note || 'Not captured')} (${bytes(b.size)})</p>`;
    return `${intro}<h4>Headers</h4><table>${headers}</table><h4>Body</h4>${body}`;
  }

  root.addEventListener('click', (e) => {
    const t = e.target.closest('[data-tab],[data-act]');
    if (!t || t.tagName === 'SELECT') return;
    if (t.dataset.tab) { openTab = openTab === t.dataset.tab ? null : t.dataset.tab; render(); return; }
    if (t.dataset.act === 'minimize') { save({ minimized: true }); openTab = null; render(); }
    if (t.dataset.act === 'restore') { save({ minimized: false }); render(); }
  });
  root.addEventListener('change', (e) => {
    if (e.target.dataset.act === 'pick') { current = e.target.value; render(); }
  });

  // The first draw happens before the host is attached, so the bar enters
  // the page fully drawn, already minimized if it was left that way.
  const mount = () => { draw(); document.body.appendChild(host); };
  if (document.body) mount(); else addEventListener('DOMContentLoaded', mount, { once: true });
})();
