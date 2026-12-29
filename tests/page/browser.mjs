// SPDX-License-Identifier: GPL-3.0-or-later
// Drives headless Chromium over its debugging port: what the tests of the page need, and no more to install.
import { spawn } from 'node:child_process';
import fs from 'node:fs';

export const sleep = (ms) => new Promise((ok) => setTimeout(ok, ms));

// MORE: further options for Chromium.
export async function launch(dir, more = []) {
  fs.mkdirSync(dir, { recursive: true });
  const proc = spawn(process.env.CHROMIUM || 'chromium', ['--headless=new', '--no-sandbox', '--disable-gpu', '--disable-dev-shm-usage',
    '--hide-scrollbars', '--no-first-run', '--remote-debugging-port=0', `--user-data-dir=${dir}`, ...more, '--window-size=1440,900', 'about:blank'], { stdio: 'ignore' });
  let port;
  for (let i = 0; i < 150 && !port; i++) {
    await sleep(100);
    try { port = fs.readFileSync(`${dir}/DevToolsActivePort`, 'utf8').split('\n')[0]; } catch { /* not up yet */ }
  }
  if (!port) { proc.kill(); throw new Error('the browser did not start'); }
  const page = (await (await fetch(`http://127.0.0.1:${port}/json`)).json()).find((t) => t.type === 'page');
  const ws = new WebSocket(page.webSocketDebuggerUrl);
  await new Promise((ok) => { ws.onopen = ok; });
  let n = 0;
  const waiting = {}, problems = [];
  const send = (method, params = {}) => new Promise((ok, no) => {
    const id = ++n;
    waiting[id] = (d) => (d.error ? no(new Error(`${method}: ${d.error.message}`)) : ok(d.result));
    ws.send(JSON.stringify({ id, method, params }));
  });
  ws.onmessage = (m) => {
    const d = JSON.parse(m.data);
    if (d.id) { waiting[d.id]?.(d); delete waiting[d.id]; return; }
    const p = d.params;
    if (d.method === 'Runtime.exceptionThrown') problems.push('page error: ' + (p.exceptionDetails.exception?.description || p.exceptionDetails.text));
    if (d.method === 'Runtime.consoleAPICalled' && p.type === 'error') problems.push('console: ' + p.args.map((a) => a.value ?? a.description).join(' '));
    // A refused address says so twice: here, with its status, and in the log.
    if (d.method === 'Network.responseReceived' && p.response.status >= 400 && !p.response.url.endsWith('/favicon.ico')) problems.push(`HTTP ${p.response.status} ${new URL(p.response.url).pathname}`);
    if (d.method === 'Log.entryAdded' && p.entry.level === 'error' && p.entry.source !== 'network') problems.push('log: ' + p.entry.text);
  };
  for (const d of ['Page', 'Runtime', 'Log', 'Network', 'DOM']) await send(d + '.enable');

  const b = {
    send, problems,
    async eval(expr) {
      const r = await send('Runtime.evaluate', { expression: expr, awaitPromise: true, returnByValue: true });
      if (r.exceptionDetails) throw new Error(`${expr}: ${r.exceptionDetails.exception?.description || r.exceptionDetails.text}`);
      return r.result.value;
    },
    // Patient: Podman does one thing at a time, and where it has no native overlay ("podman info": Native Overlay
    // Diff false) saving a project's options holds up all the others for half a minute.
    // Until EXPR is true in the page; says what it waited for, and what the page showed instead.
    async wait(expr, ms = +process.env.WAIT_MS || 150000) {
      const end = Date.now() + ms;
      let last;
      for (;;) {
        try { if (await b.eval(expr)) return; last = ''; } catch (e) { last = e.message; } // the page may be changing
        if (Date.now() > end) throw new Error(`waited ${ms / 1000} s for ${expr} ${last}`);
        await sleep(100);
      }
    },
    async goto(url) {
      await b.eval('window.__old = true');
      await send('Page.navigate', { url });
      await b.wait('!window.__old && document.readyState === "complete"');
    },
    async reload() {
      await b.eval('window.__old = true');
      await send('Page.reload');
      await b.wait('!window.__old && document.readyState === "complete"');
    },
    // A real click, at the middle of what a person sees. FIND: a selector, or JavaScript that gives the element.
    async click(find) {
      const js = /^[#.[a-z][^(]*$/.test(find) ? `document.querySelector(${JSON.stringify(find)})` : find;
      await b.wait(`(() => { const e = ${js}; return !!e && e.getClientRects().length > 0 && !e.disabled; })()`);
      const at = await b.eval(`(() => { const e = ${js}; e.scrollIntoView({ block: 'center' }); const r = e.getBoundingClientRect();
        const x = r.x + r.width / 2, y = r.y + r.height / 2, top = document.elementFromPoint(x, y);
        return { x, y, covered: !!top && !e.contains(top) && !top.contains(e) ? top.outerHTML.slice(0, 120) : '' }; })()`);
      if (at.covered) throw new Error(`${find} is covered by ${at.covered}`);
      for (const type of ['mousePressed', 'mouseReleased']) await send('Input.dispatchMouseEvent', { type, x: at.x, y: at.y, button: 'left', clickCount: 1 });
      await sleep(60);
    },
    type: (text) => send('Input.insertText', { text }),
    async fill(sel, text) {
      await b.click(sel);
      await b.eval(`document.querySelector(${JSON.stringify(sel)}).select?.()`);
      await b.type(text);
    },
    async key(key) {
      const base = { key, code: key, windowsVirtualKeyCode: { Enter: 13, Escape: 27, Tab: 9 }[key] };
      await send('Input.dispatchKeyEvent', { type: 'rawKeyDown', ...base });
      if (key === 'Enter') await send('Input.dispatchKeyEvent', { type: 'char', text: '\r', ...base });
      await send('Input.dispatchKeyEvent', { type: 'keyUp', ...base });
    },
    async files(sel, paths) {
      const { root } = await send('DOM.getDocument');
      const { nodeId } = await send('DOM.querySelector', { nodeId: root.nodeId, selector: sel });
      await send('DOM.setFileInputFiles', { nodeId, files: paths });
    },
    size: (width, height) => send('Emulation.setDeviceMetricsOverride', { width, height, deviceScaleFactor: 1, mobile: width < 600 }),
    scheme: (value) => send('Emulation.setEmulatedMedia', { features: [{ name: 'prefers-color-scheme', value }] }),
    async shot(file) {
      const r = await send('Page.captureScreenshot', { format: 'png' });
      fs.writeFileSync(file, Buffer.from(r.data, 'base64'));
    },
    close() { ws.close(); proc.kill(); },
  };
  return b;
}
