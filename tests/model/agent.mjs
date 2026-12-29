// SPDX-License-Identifier: GPL-3.0-or-later
// Talks to the page as a browser does, for tasks.mjs and uses.mjs: PAGE its address, DIR the folder of its state.
import fs from 'node:fs';

const { PAGE, DIR } = process.env;
const headers = { authorization: 'Bearer ' + fs.readFileSync(`${DIR}/state/key`, 'utf8').trim() };

export async function api(path, body, type = 'application/json') {
  const r = await fetch(PAGE + path, { method: body ? 'POST' : 'GET', headers: { ...headers, 'content-type': type }, body });
  if (!r.ok) throw new Error(`${path}: ${r.status} ${await r.text()}`);
  return r.headers.get('content-type')?.includes('json') ? r.json() : r.text();
}

export async function connect(space) {
  const ws = new WebSocket(PAGE.replace('http', 'ws') + space, { headers }), listeners = new Set();
  let n = 0;
  ws.onmessage = (m) => { const e = JSON.parse(m.data); for (const f of [...listeners]) f(e); };
  await new Promise((ok, no) => { ws.onopen = ok; ws.onerror = () => no(new Error('the agent does not answer')); });
  const until = (which, ms) => new Promise((ok, no) => {
    const t = setTimeout(() => { listeners.delete(f); no(new Error('no answer in time')); }, ms);
    const f = (e) => { if (which(e)) { clearTimeout(t); listeners.delete(f); ok(e); } };
    listeners.add(f);
  });
  const send = (cmd, ms = 120000) => { const id = 't' + ++n, said = until((e) => e.id === id, ms); ws.send(JSON.stringify({ id, ...cmd })); return said; };
  // A message, until the agent has finished: its last words, what it called and what the tools said.
  const ask = async (message, more = {}, ms = 300000) => {
    const got = { text: '', calls: [], out: '', pages: [] }, start = Date.now();
    const see = (e) => {
      if (e.type === 'message_end' && e.message?.role === 'assistant') {
        for (const b of e.message.content || []) if (b.type === 'toolCall') got.calls.push(b); else if (b.text) got.text = b.text;
        if (e.message.errorMessage) got.error = e.message.errorMessage;
      }
      if (e.type === 'tool_execution_end' && e.result?.details?.kind) got.pages.push(e.result.details);
      if (e.type === 'tool_execution_end') got.out += (e.result?.content || []).map((c) => c.text).join('');
    };
    listeners.add(see);
    const done = until((e) => e.type === 'agent_settled', ms);
    done.catch(() => {});
    try {
      const r = await send({ type: 'prompt', message, ...more });
      if (r.success === false) throw new Error(r.error);
      await done;
    } catch (e) { got.error = e.message; ws.send(JSON.stringify({ type: 'abort' })); }
    listeners.delete(see);
    return { ...got, seconds: Math.round((Date.now() - start) / 1000) };
  };
  return { send, ask, close: () => ws.close() };
}
