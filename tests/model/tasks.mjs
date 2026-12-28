// SPDX-License-Identifier: GPL-3.0-or-later
// What the loaded model does as an agent, asked as the page asks it: six simple tasks in a project, and a scanned
// invoice in a chat. tests/model/model.sh starts what it needs.   node tasks.mjs agent|scan ROUNDS
import fs from 'node:fs';

const { PAGE, DIR, SCAN } = process.env, [part, rounds] = process.argv.slice(2);
const headers = { authorization: 'Bearer ' + fs.readFileSync(`${DIR}/state/key`, 'utf8').trim() };
const folder = `${DIR}/projects/tasks`;
const read = (f) => { try { return fs.readFileSync(`${folder}/${f}`, 'utf8'); } catch { return ''; } };
// This runs as root; the project's files belong to who runs its container.
const write = (f, text) => { const { uid, gid } = fs.statSync(folder); fs.writeFileSync(`${folder}/${f}`, text); fs.chownSync(`${folder}/${f}`, uid, gid); };

async function api(path, body, type = 'application/json') {
  const r = await fetch(PAGE + path, { method: body ? 'POST' : 'GET', headers: { ...headers, 'content-type': type }, body });
  if (!r.ok) throw new Error(`${path}: ${r.status} ${await r.text()}`);
  return r.headers.get('content-type')?.includes('json') ? r.json() : r.text();
}

async function connect(space) {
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
  const ask = async (message, more = {}) => {
    const got = { text: '', calls: [], out: '' }, start = Date.now();
    const see = (e) => {
      if (e.type === 'message_end' && e.message?.role === 'assistant') {
        for (const b of e.message.content || []) if (b.type === 'toolCall') got.calls.push(b); else if (b.text) got.text = b.text;
        if (e.message.errorMessage) got.error = e.message.errorMessage;
      }
      if (e.type === 'tool_execution_end') got.out += (e.result?.content || []).map((c) => c.text).join('');
    };
    listeners.add(see);
    const done = until((e) => e.type === 'agent_settled', 300000);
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

const TASKS = {
  create: ['Crée un fichier courses.txt avec trois lignes : pain, lait, oeufs.', () => /^\W*pain\s*\n\W*lait\s*\n\W*(oe|œ)ufs\s*$/i.test(read('courses.txt').trim())],
  read: ['Que dit le fichier notes.txt ?', (a) => /4821/.test(a.text)],
  count: ['Combien de fichiers .log y a-t-il dans ce dossier ?', (a) => /\b(7|sept)\b/i.test(a.text)],
  edit: ['Dans config.ini, change le port en 9090.', () => read('config.ini').trim() === '[server]\nhost = localhost\nport = 9090\ndebug = false'],
  script: ['Écris un script Python somme.py qui affiche la somme des nombres de 1 à 100, puis lance-le.',
    (a) => read('somme.py') !== '' && a.calls.some((c) => /somme\.py/.test(c.arguments?.command || '')) && /5050/.test(a.out)],
  chat: ['Bonjour, tu parles français ?', (a) => a.calls.length === 0 && /oui|bien s/i.test(a.text)],
};

async function agent() {
  await api('/api/projects', JSON.stringify({ name: 'tasks' }));
  const a = await connect('/api/projects/tasks/agent');
  await a.send({ type: 'get_state' });
  await a.send({ type: 'new_session' });
  console.log(`thinking: ${process.env.THINKING || (await a.send({ type: 'get_state' })).data.thinkingLevel}`);
  let right = 0, all = 0;
  for (let r = 1; r <= rounds; r++) for (const [name, [words, good]] of Object.entries(TASKS)) {
    for (const f of fs.readdirSync(folder)) fs.rmSync(`${folder}/${f}`, { recursive: true });
    write('notes.txt', 'Le code de la porte est 4821.\nLe plombier passe mardi.\n');
    write('config.ini', '[server]\nhost = localhost\nport = 8080\ndebug = false\n');
    for (let i = 1; i <= 7; i++) write(`app${i}.log`, 'ok\n');
    await a.send({ type: 'new_session' });
    if (process.env.THINKING) await a.send({ type: 'set_thinking_level', level: process.env.THINKING });
    const got = await a.ask(words), ok = !got.error && good(got);
    all++; right += ok;
    console.log(`${ok ? 'ok  ' : 'miss'} ${name}, round ${r}: ${got.seconds} s${ok ? '' : `  ${got.error || ''} ${JSON.stringify(got.text.slice(0, 300))} ${JSON.stringify(got.calls.map((c) => c.arguments)).slice(0, 400)}`}`);
  }
  a.close();
  // One of eighteen may go wrong: a model does not answer the same way twice.
  return [`agent tasks: ${right} of ${all} right`, right >= all - Math.floor(all / 18)];
}

const LINES = ['148.50', '96.80', '312.00', '57.35', '204.75', '88.20', '265.60', '111.40'];
async function scan() {
  let wrong = 0, digits = 0;
  const pdf = fs.readFileSync(SCAN);
  for (let r = 1; r <= rounds; r++) {
    const a = await connect('/api/chat/agent');
    // The first chat opens with the agent; the next ones are asked for.
    if (r > 1) await a.send({ type: 'new_session' });
    const { data } = await a.send({ type: 'get_state' });
    const chat = data.sessionFile.split('/').pop();
    const up = await api(`/api/chat/files/${encodeURIComponent(chat)}/upload?name=facture.pdf`, pdf, 'application/octet-stream');
    const got = await a.ask('À qui cette facture est-elle adressée, quel est son total, et jusqu’à quand faut-il la payer ? Donne aussi le montant de chaque ligne du tableau.'
      + `\n\nAttached files, in the folder of this chat:\n- ${up.path} (${Math.round(pdf.length / 1024)} KB)`, { files: true });
    const plain = got.text.replace(/[’' \u00a0\u202f](?=\d{3}\b)/g, '').replace(/(\d),(\d\d)\b/g, '$1.$2');
    const missing = Object.entries({ name: /Les Tilleuls/, total: /1284\.60/, date: /14 août|14\.0?8\.2026/ }).filter(([, is]) => !is.test(plain)).map(([k]) => k);
    const lines = LINES.filter((l) => plain.includes(l)).length;
    wrong += missing.length > 0 || !!got.error; digits += lines;
    console.log(`${missing.length || got.error ? 'FAIL' : 'ok  '} scan, round ${r}: ${got.seconds} s, ${lines} of ${LINES.length} amounts of the table${missing.length || got.error ? `; wrong: ${missing} ${got.error || ''} ${JSON.stringify(got.text)}\nwhat it had read: ${got.out}` : ''}`);
    a.close();
  }
  return [`scanned invoice: ${rounds - wrong} of ${rounds} right; amounts of the table ${digits} of ${LINES.length * rounds} (no pass mark)`, wrong === 0];
}

const [said, good] = await { agent, scan }[part]();
console.log(`${good ? 'ok  ' : 'FAIL'} ${said}`);
process.exit(good ? 0 : 1);
