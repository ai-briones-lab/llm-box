// SPDX-License-Identifier: GPL-3.0-or-later
// llm-box web page: projects, chat with Pi (RPC records over a WebSocket), files, preview, terminal.
'use strict';

const $ = (id) => document.getElementById(id);
const el = (tag, cls, text) => {
  const e = document.createElement(tag);
  if (cls) e.className = cls;
  if (text !== undefined && text !== null) e.textContent = text;
  return e;
};
const wsUrl = (path) => (location.protocol === 'https:' ? 'wss://' : 'ws://') + location.host + path;
const clientPrefix = 'c' + Math.random().toString(36).slice(2, 8);
let reqCounter = 0;
const nextId = () => `${clientPrefix}-${++reqCounter}`;

const state = {
  projects: [],
  current: null,     // project name
  viewBase: null,    // "/view/<token>/<name>/"
  filesPath: '',
  busy: false,
  currentModel: null, // the model of this project's agent, from get_state
  boxModel: null,     // the model of the box, for every project
  sessionFile: null,  // file name of the conversation Pi has open
  models: {},        // id -> {id, loaded, context, compact_at} from the router
};

// ---------- HTTP ----------
async function api(path, opts = {}) {
  const init = { credentials: 'same-origin', ...opts };
  if (opts.json !== undefined) {
    init.method = init.method || 'POST';
    init.headers = { 'Content-Type': 'application/json' };
    init.body = JSON.stringify(opts.json);
    delete init.json;
  }
  const res = await fetch(path, init);
  if (res.status === 401) { location.href = '/login'; throw new Error('not signed in'); }
  if (!res.ok) {
    let msg = res.status + ' ' + res.statusText;
    try { const t = await res.text(); if (t) msg = t; } catch (_) { /* keep status */ }
    throw new Error(msg);
  }
  const type = res.headers.get('content-type') || '';
  return type.includes('application/json') ? res.json() : res.text();
}

// ---------- Projects ----------
async function loadProjects() {
  try {
    state.projects = await api('/api/projects');
  } catch (e) { console.error(e); return; }
  // Deleted or renamed from another page.
  if (state.current && !state.projects.some((p) => p.name === state.current)) { leaveProject(); return; }
  renderProjects();
}

// Back to the page with no project open: the simplest way to close every panel and socket.
function leaveProject() {
  location.replace(location.pathname);
}

function renderProjects() {
  const list = $('project-list');
  list.replaceChildren();
  for (const p of state.projects) {
    const li = el('li');
    if (p.name === state.current) li.classList.add('selected');
    const row = el('div', 'project-row');
    row.append(el('span', 'dot' + (p.running ? ' on' : '')), el('span', 'project-name', p.name));
    if (p.internet) row.append(el('span', 'badge net', 'internet'));
    li.append(row);
    if (p.name === state.current) {
      const actions = el('div', 'project-actions');
      const toggle = el('label', 'check');
      const cb = el('input'); cb.type = 'checkbox'; cb.checked = !!p.internet;
      cb.addEventListener('click', (ev) => ev.stopPropagation());
      cb.addEventListener('change', async () => {
        cb.disabled = true;
        chat.hold = true;
        try { await api(`/api/projects/${encodeURIComponent(p.name)}`, { method: 'PATCH', json: { internet: cb.checked } }); }
        catch (e) { alert('Could not change internet access: ' + e.message); }
        chat.wake(p.name);
        loadProjects();
      });
      toggle.append(cb, document.createTextNode(' Internet'));
      const ss = el('button', 'small', p.running ? 'Stop' : 'Start');
      ss.addEventListener('click', async (ev) => {
        ev.stopPropagation();
        ss.disabled = true;
        try {
          await api(`/api/projects/${encodeURIComponent(p.name)}/${p.running ? 'stop' : 'start'}`, { method: 'POST' });
          if (!p.running) chat.wake(p.name);
        } catch (e) { alert(e.message); }
        loadProjects();
      });
      const rn = el('button', 'small', 'Rename');
      rn.addEventListener('click', async (ev) => {
        ev.stopPropagation();
        const to = (prompt(`New name for ${p.name} (lowercase letters, digits and -):`, p.name) || '').trim();
        if (!to || to === p.name) return;
        try { await api(`/api/projects/${encodeURIComponent(p.name)}/rename`, { json: { name: to } }); }
        catch (e) { alert('Could not rename: ' + e.message); return; }
        state.current = null;
        await loadProjects();
        selectProject(to);
      });
      const del = el('button', 'small danger', 'Delete');
      del.addEventListener('click', async (ev) => {
        ev.stopPropagation();
        const typed = prompt(`Delete ${p.name} for good: its files, its conversations and its container. `
          + 'This cannot be undone.\n\nType the name of the project to confirm:');
        if (typed === null) return;
        if (typed.trim() !== p.name) { alert('The name does not match: nothing was deleted.'); return; }
        try { await api(`/api/projects/${encodeURIComponent(p.name)}`, { method: 'DELETE' }); }
        catch (e) { alert('Could not delete: ' + e.message); return; }
        leaveProject();
      });
      actions.append(toggle, ss, rn, del);
      li.append(actions);
    }
    li.addEventListener('click', () => selectProject(p.name));
    list.append(li);
  }
}

$('new-project').addEventListener('submit', async (ev) => {
  ev.preventDefault();
  const name = $('new-name').value.trim();
  const err = $('new-error');
  err.hidden = true;
  try {
    await api('/api/projects', { json: { name, internet: $('new-internet').checked } });
    $('new-name').value = '';
    await loadProjects();
    selectProject(name);
  } catch (e) { err.textContent = e.message; err.hidden = false; }
});

async function selectProject(name) {
  if (state.current === name) { document.body.classList.remove('menu-open'); return; }
  state.current = name;
  state.viewBase = null;
  state.filesPath = '';
  $('current-project').textContent = name;
  document.body.classList.remove('menu-open');
  renderProjects();
  try { location.hash = encodeURIComponent(name); } catch (_) { /* ignore */ }
  chat.connect(name);
  try { state.viewBase = (await api(`/api/projects/${encodeURIComponent(name)}/view`)).base; }
  catch (e) { console.error(e); }
  loadFiles('');
  clearPreview();
  $('preview-path').value = '';
  term.reset();
  if (activeTab === 'terminal') term.connect(name);
}

// ---------- Models ----------
// One model for the whole box (the router holds one at a time): the server keeps the choice
// and puts every project's agent on it.
async function loadModels() {
  const sel = $('model-select');
  let models = [];
  try {
    const [list, box] = await Promise.all([api('/api/models'), api('/api/model')]);
    models = list;
    if (box.model) state.boxModel = box.model;
  } catch (e) { console.error(e); }
  state.models = Object.fromEntries(models.map((m) => [m.id, m]));
  sel.replaceChildren();
  for (const m of models) {
    const note = (m.chat_only ? ' · chat only' : '')
      + (m.loaded ? ' (loaded)' : m.status === 'loading' ? ' (loading…)' : '');
    const o = el('option', null, m.id + note);
    o.value = m.id;
    sel.append(o);
  }
  if (state.boxModel) setModelSelect(state.boxModel);
}
function setModelSelect(id) {
  const sel = $('model-select');
  if (![...sel.options].some((o) => o.value === id)) {
    const o = el('option', null, id); o.value = id; sel.append(o);
  }
  sel.value = id;
  const only = !!(state.models[id] && state.models[id].chat_only);
  $('model-note').hidden = !only;
  if (only) $('model-note').textContent = `${id} can only chat: it cannot read files, run commands or look online.`;
}
// Follows a model the router is loading until it is there (a big one takes a while).
let loadingTimer = null;
function followLoading() {
  clearInterval(loadingTimer);
  const until = Date.now() + 15 * 60 * 1000;
  loadingTimer = setInterval(async () => {
    await loadModels();
    const m = state.models[state.boxModel];
    if (!m || m.loaded || m.status === 'failed' || Date.now() > until) {
      clearInterval(loadingTimer);
      if (m && m.status === 'failed') sysLine(`The model ${m.id} did not load (llm-box report on the box).`, true);
    }
  }, 3000);
}
function boxModelChanged(id) {
  state.boxModel = id;
  sysLine(`Model for every project: ${id}`);
  loadModels();
  followLoading();
  chat.send({ type: 'get_state' });
}
$('model-select').addEventListener('change', async () => {
  const id = $('model-select').value;
  try {
    await api('/api/model', { method: 'PUT', json: { model: id } });
    if (id !== state.boxModel) boxModelChanged(id);
  } catch (e) {
    sysLine(e.message, true);
    if (state.boxModel) setModelSelect(state.boxModel);
  }
});

// Pi's levels off..max, shown as four: each level's budget caps the thinking tokens in llama.cpp.
function thinkingChoice(level) {
  if (!level || level === 'off') return 'off';
  if (level === 'minimal') return 'low';
  if (level === 'xhigh' || level === 'max') return 'high';
  return level;
}
function setThinking(level) {
  const s = $('think-select');
  s.value = thinkingChoice(level);
  s.classList.toggle('on', s.value !== 'off');
}
$('think-select').addEventListener('change', () => {
  chat.send({ type: 'set_thinking_level', level: $('think-select').value });
});

// ---------- Light markdown (code fences and inline code only; everything as text nodes) ----------
function renderText(container, text) {
  container.replaceChildren();
  const parts = String(text).split(/```/);
  parts.forEach((part, i) => {
    if (i % 2 === 1) {
      const nl = part.indexOf('\n');
      const body = nl >= 0 && /^[\w+-]*$/.test(part.slice(0, nl).trim()) ? part.slice(nl + 1) : part;
      container.append(el('pre', 'codeblock', body.replace(/\n$/, '')));
    } else if (part) {
      const span = el('span');
      part.split(/(`[^`\n]+`)/).forEach((seg) => {
        if (seg.length > 2 && seg.startsWith('`') && seg.endsWith('`')) span.append(el('code', 'inline-code', seg.slice(1, -1)));
        else if (seg) span.append(document.createTextNode(seg));
      });
      container.append(span);
    }
  });
}


// ---------- Markdown ----------
// The model's answers as Markdown: markdown-it without raw HTML or images (an image would load
// from anywhere), DOMPurify over its output, and links in a new tab. The page's security policy
// also keeps any script out.
const md = window.markdownit && window.DOMPurify
  ? window.markdownit({ html: false, linkify: true, breaks: true }).disable(['image'])
  : null;
// Only links written out (https://…, www.…): a file name such as fizz.py is not a web address.
if (md) md.linkify.set({ fuzzyLink: false });
function renderMarkdown(container, text) {
  if (!md) { renderText(container, text); return; }
  container.innerHTML = DOMPurify.sanitize(md.render(String(text)), {
    FORBID_TAGS: ['img', 'style', 'form', 'input', 'button', 'textarea', 'select', 'iframe'],
  });
  container.classList.add('markdown');
  for (const a of container.querySelectorAll('a[href]')) { a.target = '_blank'; a.rel = 'noopener noreferrer'; }
  for (const pre of container.querySelectorAll('pre')) pre.classList.add('codeblock');
  for (const c of container.querySelectorAll('code')) if (!c.closest('pre')) c.classList.add('inline-code');
  for (const t of container.querySelectorAll('table')) {
    const wrap = el('div', 'table-wrap'); t.replaceWith(wrap); wrap.append(t);
  }
}

// At most one redraw per frame for a block that grows token by token.
function redraw(block, fn) {
  if (block.raf) return;
  block.raf = requestAnimationFrame(() => { block.raf = 0; fn(); });
}

// The arguments of a tool call still being written, as far as they go: closes the open string,
// arrays and objects, and drops a key that has no value yet.
function partialJson(s) {
  try { return JSON.parse(s); } catch (_) { /* still growing */ }
  const close = (text) => {
    const stack = [];
    let inStr = false, esc = false, hex = 0, cut = text.length, lastComma = -1;
    for (let i = 0; i < text.length; i++) {
      const c = text[i];
      if (inStr) {
        if (hex) { hex--; if (!hex) cut = text.length; continue; }
        if (esc) { esc = false; if (c === 'u') { hex = 4; cut = i - 1; } continue; }
        if (c === '\\') { esc = true; continue; }
        if (c === '"') inStr = false;
        continue;
      }
      if (c === '"') inStr = true;
      else if (c === '{') stack.push('}');
      else if (c === '[') stack.push(']');
      else if (c === '}' || c === ']') stack.pop();
      else if (c === ',') lastComma = i;
    }
    let out = text;
    if (inStr) {
      if (hex) out = out.slice(0, cut);
      else if (esc) out = out.slice(0, -1);
      out += '"';
    }
    out = out.replace(/\s+$/, '');
    if (out.endsWith(',')) out = out.slice(0, -1);
    // A key without its value yet: no answer, so the caller drops it.
    if (out.endsWith(':')) return { out: null, lastComma };
    return { out: out + stack.reverse().join(''), lastComma };
  };
  let text = s;
  for (let tries = 0; tries < 3; tries++) {
    const { out, lastComma } = close(text);
    if (out !== null) try { return JSON.parse(out); } catch (_) { /* a key without its value: drop it */ }
    if (lastComma < 0) break;
    text = text.slice(0, lastComma);
  }
  return s.trimStart().startsWith('{') ? {} : null;
}

// What a tool call puts into a file, to watch it being written: the content of a write, the
// replaced and new lines of an edit, a long command. Null for the others.
function toolInput(name, args) {
  if (!args || typeof args !== 'object') return null;
  if (typeof args.content === 'string' && (name === 'write' || name === '')) return [{ text: args.content }];
  const edits = Array.isArray(args.edits) ? args.edits
    : (typeof args.oldText === 'string' || typeof args.newText === 'string') ? [args] : null;
  if (edits) {
    const parts = [];
    edits.forEach((e, i) => {
      if (!e || typeof e !== 'object') return;
      if (i > 0) parts.push({ text: '⋯\n', cls: 'sep' });
      if (typeof e.oldText === 'string') parts.push({ text: prefixLines(e.oldText, '- '), cls: 'del' });
      if (typeof e.newText === 'string') parts.push({ text: prefixLines(e.newText, '+ '), cls: 'add' });
    });
    return parts.length ? parts : null;
  }
  if (typeof args.command === 'string' && (args.command.includes('\n') || args.command.length > 90)) return [{ text: args.command }];
  return null;
}
function prefixLines(text, p) {
  return text.replace(/\n$/, '').split('\n').map((l) => p + l).join('\n') + '\n';
}
function showToolInput(d, name, args) {
  const box = d.querySelector('.tool-input');
  const parts = toolInput(name, args);
  if (!parts) { box.hidden = true; return; }
  const follow = box.scrollHeight - box.scrollTop - box.clientHeight < 40;
  box.replaceChildren(...parts.map((p) => (p.cls ? el('span', p.cls, p.text) : document.createTextNode(p.text))));
  box.hidden = false;
  if (follow) box.scrollTop = box.scrollHeight;
}

// ---------- Chat ----------
const messagesEl = $('messages');
const nearBottom = () => messagesEl.scrollHeight - messagesEl.scrollTop - messagesEl.clientHeight < 80;
const scrollDown = (force) => { if (force || nearBottom()) messagesEl.scrollTop = messagesEl.scrollHeight; };

function shortArgs(args) {
  if (!args || typeof args !== 'object') return '';
  const v = args.path ?? args.command ?? args.pattern ?? args.file_path;
  const s = v !== undefined ? String(v) : JSON.stringify(args);
  return s.length > 90 ? s.slice(0, 90) + '…' : s;
}
function resultText(result) {
  if (!result) return '';
  if (typeof result === 'string') return result;
  if (Array.isArray(result.content)) {
    return result.content.map((c) => (c.type === 'text' ? c.text : c.type === 'image' ? '[image]' : '')).join('\n');
  }
  if (Array.isArray(result)) return result.map((c) => (c && c.type === 'text' ? c.text : '')).join('\n');
  return JSON.stringify(result, null, 2);
}
function messageText(content) {
  if (typeof content === 'string') return content;
  if (Array.isArray(content)) return content.filter((c) => c.type === 'text').map((c) => c.text).join('\n');
  return '';
}

const chat = {
  ws: null,
  project: null,
  retry: 0,
  timer: null,
  pending: {},        // request id -> command type
  live: null,         // { el, blocks: {index: {kind, el, text, args}} } for the streaming assistant message
  tools: {},          // toolCallId -> details element
  hold: false,        // the internet switch is restarting the agent
  note: null,         // something the server says once (the container was made anew), not yet under a loaded conversation
  noted: new Set(),   // the notes already shown there

  connect(project) {
    this.close();
    this.project = project;
    this.retry = 0;
    this.note = null;
    messagesEl.replaceChildren();
    this.open();
  },
  close() {
    clearTimeout(this.timer);
    if (this.ws) { this.ws.onclose = null; this.ws.close(); this.ws = null; }
    this.project = null;
    setBusy(false);
    showUsage(null);
    setComposer(false);
  },
  open() {
    const project = this.project;
    if (!project) return;
    setConn('connecting…');
    const ws = new WebSocket(wsUrl(`/api/projects/${encodeURIComponent(project)}/agent`));
    this.ws = ws;
    ws.onopen = () => {
      this.retry = 0;
      setConn('');
      setComposer(true);
      this.send({ type: 'get_state' });
      this.send({ type: 'get_messages' });
    };
    ws.onmessage = (ev) => {
      let rec;
      try { rec = JSON.parse(ev.data); } catch (_) { return; }
      this.handle(rec);
    };
    ws.onclose = async () => {
      if (this.ws !== ws) return;
      setComposer(false);
      setBusy(false);
      // The internet switch is restarting the agent: wake() reconnects once it is done.
      if (this.hold) { this.ws = null; setConn('restarting the agent…'); return; }
      // Reconnecting would start a stopped project again: wait for its Start button.
      await loadProjects();
      if (this.ws !== ws || this.project !== project) return;
      if (state.projects.some((p) => p.name === project && !p.running)) {
        this.ws = null;
        setConn('project stopped: press Start to talk to the agent');
        return;
      }
      const delay = Math.min(15000, 500 * 2 ** this.retry++);
      setConn(`disconnected, retrying in ${Math.round(delay / 1000)} s`);
      this.timer = setTimeout(() => { if (this.project === project) this.open(); }, delay);
    };
  },
  // After the project started again: reconnect a page left waiting.
  wake(project) {
    this.hold = false;
    if (this.project === project && !this.ws) { clearTimeout(this.timer); this.open(); }
  },
  send(cmd) {
    if (!this.ws || this.ws.readyState !== WebSocket.OPEN) return null;
    const id = cmd.id || nextId();
    this.pending[id] = cmd.type;
    this.ws.send(JSON.stringify({ ...cmd, id }));
    return id;
  },

  handle(rec) {
    this.dispatch(rec);
    waiting.place();
  },
  dispatch(rec) {
    switch (rec.type) {
      case 'response': return this.onResponse(rec);
      case 'llmbox_status': return this.onStatus(rec);
      case 'llmbox_model': if (rec.model !== state.boxModel) boxModelChanged(rec.model); return;
      case 'agent_start': setBusy(true); waiting.start(); return;
      case 'agent_settled': setBusy(false); this.live = null; this.send({ type: 'get_session_stats' }); return;
      case 'message_start': return this.onMessageStart(rec.message);
      case 'message_update': waiting.stop(); return this.onMessageUpdate(rec.assistantMessageEvent);
      case 'message_end': return this.onMessageEnd(rec.message);
      case 'tool_execution_start': waiting.stop(); return this.onToolStart(rec);
      case 'tool_execution_update': return this.onToolUpdate(rec);
      case 'tool_execution_end': this.onToolEnd(rec); if (state.busy) waiting.start(); return;
      case 'compaction_start': sysLine('Compacting the conversation…'); return;
      case 'compaction_end': return this.onCompactionEnd(rec);
      case 'auto_retry_start': sysLine('Model error, retrying…'); return;
      default: return;
    }
  },

  onResponse(rec) {
    const mine = rec.id && rec.id in this.pending;
    const kind = rec.command || this.pending[rec.id];
    if (rec.id) delete this.pending[rec.id];
    if (!rec.success) {
      if (mine || !rec.id) sysLine(`${kind || 'command'} failed: ${rec.error || 'unknown error'}`, true);
      return;
    }
    // Another page changed the conversation: Pi is shared, follow it.
    if (!mine && (kind === 'new_session' || kind === 'switch_session' || kind === 'set_thinking_level')) {
      this.send({ type: 'get_messages' }); this.send({ type: 'get_state' }); return;
    }
    // The server puts the agent on the box's model (on start, after a model change or a conversation switch).
    if (rec.id === 'llmbox-model' && kind === 'set_model') {
      if (rec.data && rec.data.id) { state.currentModel = rec.data.id; this.send({ type: 'get_session_stats' }); }
      return;
    }
    if (!mine) return;
    if (rec.id === usage.req) { usage.req = null; usage.messages = (rec.data || {}).messages || []; renderUsagePanel(); return; }
    const data = rec.data || {};
    if (kind === 'get_messages') { this.renderHistory(data.messages || []); this.send({ type: 'get_session_stats' }); }
    else if (kind === 'get_session_stats') showUsage(data);
    else if (kind === 'get_state') {
      if (data.model && data.model.id && data.model.id !== 'unknown') { state.currentModel = data.model.id; }
      setBusy(!!data.isStreaming);
      // A page opened in the middle of an answer: only a model that is loading is sure to be waited for.
      if (data.isStreaming && !this.live) waiting.start(true);
      setThinking(data.thinkingLevel);
      state.sessionFile = (data.sessionFile || '').split('/').pop();
    } else if (kind === 'set_thinking_level') {
      this.send({ type: 'get_state' });
    } else if (kind === 'new_session' || kind === 'switch_session') {
      if (data.cancelled) return;
      // Pi starts a new conversation at the project's default (off): keep the menu's level.
      const think = $('think-select').value;
      if (kind === 'new_session' && think !== 'off') {
        this.send({ type: 'set_thinking_level', level: think });
      }
      this.send({ type: 'get_messages' });
      this.send({ type: 'get_state' });
    }
  },

  onStatus(rec) {
    const text = `Agent ${rec.pi}${rec.detail ? ': ' + rec.detail : ''}`;
    sysLine(text, rec.pi === 'exited');
    // Comes with every status while that agent lives: shown once here, and once more under the
    // conversation, whose loading clears these lines.
    if (rec.note && rec.note !== this.note && !this.noted.has(this.project + '\n' + rec.note)) {
      this.note = rec.note;
      sysLine(rec.note);
    }
    if (rec.pi === 'exited') setBusy(false);
    if (rec.pi === 'running') { this.send({ type: 'get_state' }); }
  },

  renderHistory(messages) {
    messagesEl.replaceChildren();
    this.live = null;
    this.tools = {};
    if (!messages.length) messagesEl.append(el('p', 'empty', 'New conversation. The agent works in this project\'s folder.'));
    for (const m of messages) {
      if (m.role === 'user') this.addUser(messageText(m.content));
      else if (m.role === 'assistant') this.addAssistant(m);
      else if (m.role === 'toolResult') this.finishTool(m.toolCallId, m.toolName, { content: m.content }, m.isError, null);
      else if (m.role === 'compactionSummary') messagesEl.append(this.summaryBlock(m.summary));
    }
    if (this.note) {
      sysLine(this.note);
      this.noted.add(this.project + '\n' + this.note);
      this.note = null;
    }
    scrollDown(true);
  },

  addUser(text) {
    const empty = messagesEl.querySelector('.empty');
    if (empty) empty.remove();
    messagesEl.append(el('div', 'msg user', text));
  },
  addAssistant(m) {
    const box = el('div', 'msg assistant');
    for (const block of m.content || []) {
      if (block.type === 'text' && block.text) { const t = el('div', 'text'); renderMarkdown(t, block.text); box.append(t); }
      else if (block.type === 'thinking' && block.thinking) box.append(el('div', 'thinking', block.thinking));
      else if (block.type === 'toolCall') box.append(this.toolBlock(block.id, block.name, block.arguments));
    }
    if (m.stopReason === 'error' && m.errorMessage) box.append(el('div', 'sys bad', m.errorMessage));
    if (m.stopReason === 'aborted') box.append(el('div', 'sys', 'Stopped.'));
    if (m.stopReason === 'length') box.append(el('div', 'sys', 'Cut off: the answer reached the longest length this model may write.'));
    const u = usageLine(m);
    if (u) box.append(el('div', 'usage-line', u));
    messagesEl.append(box);
    return box;
  },

  toolBlock(id, name, args) {
    if (id && this.tools[id]) return this.tools[id];
    const d = el('details', 'tool');
    const s = el('summary');
    s.append(el('span', 'tool-name', name || 'tool'), document.createTextNode(' '), el('span', 'tool-args', shortArgs(args)), el('span', 'tool-state', '…'));
    const input = el('pre', 'tool-input');
    input.hidden = true;
    d.append(s, input, el('pre', 'tool-output', ''));
    d.dataset.name = name || '';
    if (args) { d.dataset.args = JSON.stringify(args); showToolInput(d, name || '', args); }
    if (id) this.tools[id] = d;
    return d;
  },
  finishTool(id, name, result, isError, args) {
    let d = id && this.tools[id];
    if (!d) { d = this.toolBlock(id, name, args); messagesEl.append(d); }
    d.querySelector('.tool-output').textContent = resultText(result);
    d.classList.add(isError ? 'error' : 'done');
    d.querySelector('.tool-state').textContent = isError ? ' failed' : ' ✓';
    let a = args;
    if (!a && d.dataset.args) { try { a = JSON.parse(d.dataset.args); } catch (_) { a = null; } }
    const tool = name || d.dataset.name;
    if (!isError && a && (tool === 'write' || tool === 'edit') && typeof a.path === 'string' && /\.html?$/i.test(a.path)) {
      const rel = relativePath(a.path);
      if (!d.nextElementSibling || !d.nextElementSibling.classList.contains('open-preview')) {
        const b = el('button', 'small open-preview', `Open ${rel} in preview`);
        b.addEventListener('click', () => openPreview(rel));
        d.after(b);
      }
    }
  },

  onMessageStart(m) {
    if (!m) return;
    if (m.role === 'user') { this.addUser(messageText(m.content)); scrollDown(true); return; }
    if (m.role === 'assistant') {
      const empty = messagesEl.querySelector('.empty');
      if (empty) empty.remove();
      const box = el('div', 'msg assistant');
      messagesEl.append(box);
      this.live = { el: box, blocks: {} };
      scrollDown();
    }
  },
  onMessageUpdate(ev) {
    if (!ev || !this.live) return;
    const blocks = this.live.blocks;
    const i = ev.contentIndex;
    const get = (kind) => {
      let b = blocks[i];
      if (!b) {
        b = { kind, text: '' };
        if (kind === 'text') b.el = el('div', 'text');
        else if (kind === 'thinking') b.el = el('div', 'thinking');
        else b.el = this.toolBlock(null, '', null);
        blocks[i] = b;
        this.live.el.append(b.el);
      }
      return b;
    };
    switch (ev.type) {
      case 'text_start': get('text'); break;
      case 'text_delta': {
        const b = get('text'); b.text += ev.delta || '';
        redraw(b, () => { renderMarkdown(b.el, b.text); scrollDown(); });
        break;
      }
      case 'text_end': { const b = get('text'); b.text = ev.content ?? b.text; renderMarkdown(b.el, b.text); break; }
      case 'thinking_start': get('thinking'); break;
      case 'thinking_delta': { const b = get('thinking'); b.text += ev.delta || ''; b.el.textContent = b.text; break; }
      case 'thinking_end': { const b = get('thinking'); b.text = ev.content ?? b.text; b.el.textContent = b.text; break; }
      case 'toolcall_start': {
        const b = get('tool');
        b.el.dataset.name = ev.toolName || '';
        b.el.querySelector('.tool-name').textContent = ev.toolName || 'tool';
        if (ev.id) { b.id = ev.id; this.tools[ev.id] = b.el; }
        b.el.querySelector('.tool-state').textContent = ' writing…';
        break;
      }
      case 'toolcall_delta': {
        // The arguments arrive as JSON text, a few characters at a time: what is already there
        // (the file's path, its content so far) shows in the block, open or not.
        const b = get('tool'); b.text += ev.delta || '';
        redraw(b, () => {
          const args = partialJson(b.text);
          const name = b.el.dataset.name;
          b.el.querySelector('.tool-args').textContent = args ? shortArgs(args) : '';
          if (args) showToolInput(b.el, name, args);
          b.el.querySelector('.tool-state').textContent = ` writing… ${fmtK(b.text.length)} characters`;
        });
        break;
      }
      case 'toolcall_end': {
        const b = get('tool'); const tc = ev.toolCall || {};
        if (b.raf) { cancelAnimationFrame(b.raf); b.raf = 0; }
        b.el.dataset.name = tc.name || b.el.dataset.name;
        b.el.querySelector('.tool-name').textContent = tc.name || 'tool';
        b.el.querySelector('.tool-args').textContent = shortArgs(tc.arguments);
        b.el.querySelector('.tool-state').textContent = '…';
        if (tc.arguments) { b.el.dataset.args = JSON.stringify(tc.arguments); showToolInput(b.el, tc.name || '', tc.arguments); }
        if (tc.id) this.tools[tc.id] = b.el;
        break;
      }
      default: break;
    }
    scrollDown();
  },
  onMessageEnd(m) {
    if (!m || m.role !== 'assistant') return;
    if (this.live) {
      // The final message is authoritative: rebuild the bubble from it, keeping tool blocks (and their ids).
      const old = this.live.el;
      for (const block of m.content || []) {
        if (block.type === 'toolCall' && block.id && !this.tools[block.id]) {
          const b = Object.values(this.live.blocks).find((x) => x.kind === 'tool' && !x.id);
          if (b) { b.id = block.id; this.tools[block.id] = b.el; }
        }
      }
      const fresh = this.addAssistant(m);
      old.replaceWith(fresh);
      this.live = null;
    } else {
      this.addAssistant(m);
    }
    scrollDown();
  },
  onToolStart(rec) {
    let d = this.tools[rec.toolCallId];
    if (!d) { d = this.toolBlock(rec.toolCallId, rec.toolName, rec.args); messagesEl.append(d); }
    if (rec.args) d.dataset.args = JSON.stringify(rec.args);
    d.querySelector('.tool-state').textContent = ' running';
    scrollDown();
  },
  onToolUpdate(rec) {
    const d = this.tools[rec.toolCallId];
    if (d && rec.partialResult) { d.querySelector('.tool-output').textContent = resultText(rec.partialResult); scrollDown(); }
  },
  onToolEnd(rec) {
    this.finishTool(rec.toolCallId, rec.toolName, rec.result, rec.isError, rec.args);
    scrollDown();
    if (activeTab === 'files') loadFiles(state.filesPath);
  },
  onCompactionEnd(rec) {
    const r = rec.result;
    if (r) {
      sysLine(`Older messages summarised: about ${fmtK(r.tokensBefore || 0)} tokens before, ${fmtK(r.estimatedTokensAfter || 0)} after.`);
      messagesEl.append(this.summaryBlock(r.summary));
      scrollDown();
    } else if (rec.aborted) sysLine('Summary stopped.');
    // A summary asked from the page reports its failure in the command's answer.
    else if (rec.reason !== 'manual') sysLine(`Summary failed: ${rec.errorMessage || 'unknown error'}`, true);
    this.send({ type: 'get_session_stats' });
  },
  summaryBlock(text) {
    const d = el('details', 'tool summary');
    d.append(el('summary', null, 'Summary of the earlier messages (what the model now sees of them)'), el('pre', null, text || ''));
    return d;
  },
};

function sysLine(text, bad) {
  messagesEl.append(el('div', 'sys' + (bad ? ' bad' : ''), text));
  scrollDown();
}
function setBusy(b) {
  state.busy = b;
  $('busy').hidden = !b;
  $('stop-btn').disabled = !b;
  if (!b) waiting.stop();
  if (usage.open) renderUsagePanel();
}

// The line under the last message until the model's first word: a model that is loading, or one
// that reads a long conversation without a graphics card, can be silent for minutes.
const waiting = {
  node: null,
  timer: null,
  start(onlyLoading = false) {
    if (this.node) return;
    const label = el('span'), seconds = el('span');
    seconds.setAttribute('aria-hidden', 'true');
    const node = el('div', 'sys waiting');
    node.setAttribute('role', 'status');
    node.hidden = true;
    node.append(el('span', 'spinner'), label, seconds);
    this.node = node;
    const began = Date.now();
    let loading = false;
    const look = async () => {
      let m = null;
      try { m = (await api('/api/models')).find((x) => x.id === (state.boxModel || state.currentModel)); } catch (_) { /* asked again */ }
      if (this.node !== node) return;
      const was = loading;
      loading = !!m && !m.loaded && m.status !== 'failed';
      if (was && !loading) loadModels();
      const text = loading ? `Loading the model ${m.id}…`
        : 'The model is reading the conversation…';
      if (label.textContent !== text) label.textContent = text;
      node.hidden = onlyLoading && !loading;
      this.place();
    };
    let ticks = 0;
    this.timer = setInterval(() => {
      const s = Math.round((Date.now() - began) / 1000);
      seconds.textContent = s >= 3 ? `${s} s` : '';
      if (++ticks % 2 === 0) look();
    }, 1000);
    look();
  },
  stop() {
    clearInterval(this.timer);
    if (this.node) this.node.remove();
    this.node = null;
  },
  // Stays last, whatever was added to the conversation.
  place() {
    if (!this.node || messagesEl.lastElementChild === this.node) return;
    messagesEl.append(this.node);
    scrollDown();
  },
};
function setConn(text) { $('conn').textContent = text; }

const plural = (n, word) => `${n || 0} ${word}${n === 1 ? '' : 's'}`;
const fmtInt = (n) => Math.round(n || 0).toLocaleString('en-US').replace(/,/g, ' ');
const fmtK = (n) => (n >= 100000 ? `${Math.round(n / 1000)}k` : n >= 1000 ? `${(n / 1000).toFixed(1)}k` : String(n));
function fmtDuration(ms) {
  const s = ms / 1000;
  if (s < 60) return `${s.toFixed(1)} s`;
  return `${Math.floor(s / 60)} min ${Math.round(s % 60)} s`;
}

// Under each answer: what the model read (and how much of it came from llama.cpp's memory of the
// conversation), what it wrote, and how long it took.
function usageLine(m) {
  const u = m.usage;
  if (!u || !(u.input || u.output || u.cacheRead)) return '';
  const read = (u.input || 0) + (u.cacheRead || 0);
  let s = `read ${fmtInt(read)} tokens`;
  if (u.cacheRead) s += ` (${fmtInt(u.cacheRead)} from memory)`;
  s += `, wrote ${fmtInt(u.output)}`;
  if (m.durationMs) s += `, ${fmtDuration(m.durationMs)}`;
  return s;
}

// ---------- Context usage ----------
// The meter in the status line, and the panel it opens: what fills the model's context (the
// text it reads again at each step), and where Pi will summarise the older messages.
const usage = {
  stats: null,     // Pi's get_session_stats
  messages: null,  // the messages in the context, asked for when the panel is open
  req: null,       // id of that get_messages request (answered here, not drawn in the chat)
  open: false,
};

const USAGE_PARTS = [
  ['system', 'Instructions and tools', 'what Pi tells the model before the conversation: its role, its tools, the project\'s AGENTS.md'],
  ['summary', 'Summary of earlier messages', 'written by the model when the context was full'],
  ['user', 'Your messages', ''],
  ['answer', 'Answers', 'the model\'s text, reasoning and commands'],
  ['tools', 'Command output', 'what the commands printed, read back by the model'],
];

// About 4 characters a token: only used to split the measured total between the parts.
const estTokens = (s) => Math.ceil((s || '').length / 4);
function messagePart(m) {
  switch (m.role) {
    case 'user': case 'custom': return ['user', estTokens(messageText(m.content))];
    case 'assistant': {
      let n = 0;
      for (const b of m.content || []) {
        if (b.type === 'text') n += estTokens(b.text);
        else if (b.type === 'thinking') n += estTokens(b.thinking);
        else if (b.type === 'toolCall') n += estTokens(b.name) + estTokens(JSON.stringify(b.arguments || {}));
      }
      return ['answer', n];
    }
    case 'toolResult': return ['tools', estTokens(messageText(m.content))];
    case 'bashExecution': return m.excludeFromContext ? null : ['tools', estTokens(m.command) + estTokens(m.output)];
    case 'compactionSummary': case 'branchSummary': return ['summary', estTokens(m.summary)];
    default: return null;
  }
}

// The total is measured by the model (Pi's contextUsage). The instructions are what the first
// answer since the last summary read beyond the messages before it; the rest is shared between
// the messages in proportion to their size.
function usageParts(total, messages) {
  const est = [];
  let since = 0;
  messages.forEach((m, i) => { if (m.role === 'compactionSummary') since = i; });
  let system = null;
  for (let i = 0; i < messages.length; i++) {
    const m = messages[i];
    if (m.role === 'assistant' && i > since && m.usage && (m.usage.input || m.usage.cacheRead)) {
      const before = est.reduce((a, [, n]) => a + n, 0);
      system = Math.max(0, m.usage.input + (m.usage.cacheRead || 0) + (m.usage.cacheWrite || 0) - before);
      break;
    }
    const p = messagePart(m);
    if (p) est.push(p);
  }
  const all = messages.map(messagePart).filter(Boolean);
  const sum = all.reduce((a, [, n]) => a + n, 0);
  if (total == null) total = (system || 0) + sum;
  if (system == null || system > total) system = Math.max(0, total - sum);
  const factor = sum ? (total - system) / sum : 0;
  const parts = { system, summary: 0, user: 0, answer: 0, tools: 0 };
  for (const [k, n] of all) parts[k] += n * factor;
  return parts;
}

function showUsage(d) {
  usage.stats = d;
  const box = $('usage');
  const c = d && d.contextUsage;
  if (!c || !c.contextWindow) { box.hidden = true; closeUsagePanel(); return; }
  const pct = c.percent == null ? null : Math.min(100, Math.round(c.percent));
  $('usage-bar').style.width = `${pct || 0}%`;
  box.classList.toggle('high', pct != null && pct >= 80);
  $('usage-text').textContent = pct == null
    ? `context ? of ${fmtK(c.contextWindow)}`
    : `context ${fmtK(c.tokens || 0)} of ${fmtK(c.contextWindow)} (${pct}%)`;
  box.hidden = false;
  if (usage.open) usage.req = chat.send({ type: 'get_messages' });
}

function renderUsagePanel() {
  const d = usage.stats;
  const c = d && d.contextUsage;
  if (!c) return;
  const win = c.contextWindow;
  const model = state.models[state.currentModel];
  const compactAt = model && model.compact_at;
  const total = c.tokens;
  const parts = usageParts(total, usage.messages || []);
  const used = total ?? Object.values(parts).reduce((a, b) => a + b, 0);
  const pc = (n) => `${(100 * n / win).toFixed(1)}%`;

  $('up-used').textContent = total == null ? 'Used: known after the next answer' : `${Math.round(100 * used / win)}% used`;
  $('up-total').textContent = `${fmtK(Math.round(used))} / ${fmtK(win)}`;

  const bar = $('up-bar');
  bar.replaceChildren();
  const seg = (cls, n) => { if (n > 0) { const s = el('span', cls); s.style.width = pc(n); bar.append(s); } };
  for (const [k] of USAGE_PARTS) seg(`p-${k}`, parts[k]);
  const reserve = compactAt ? win - compactAt : 0;
  seg('p-free', Math.max(0, win - reserve - used));
  seg('p-reserve', Math.min(reserve, win - used));

  $('up-compact').textContent = compactAt
    ? `Above ${fmtK(compactAt)} tokens (${Math.round(100 * compactAt / win)}%), Pi replaces the older messages with a summary written by the model.`
    : '';

  const rows = $('up-rows');
  rows.replaceChildren();
  const row = (cls, label, n, hint) => {
    const tr = el('tr', cls);
    const name = el('td', 'up-name');
    name.append(el('span', `sw p-${cls}`), document.createTextNode(label));
    if (hint) name.title = hint;
    tr.append(name, el('td', 'num', fmtInt(n)), el('td', 'num', pc(n)));
    rows.append(tr);
  };
  for (const [k, label, hint] of USAGE_PARTS) if (parts[k] >= 1 || k === 'system') row(k, label, parts[k], hint);
  if (reserve) row('reserve', 'Room kept for the summary', reserve, 'the model needs it to write the summary and its next answer');
  row('free', 'Free space', Math.max(0, win - reserve - used));

  const t = d.tokens || {};
  $('up-session').textContent = `This conversation: ${plural(d.userMessages, 'message')} from you, ${plural(d.toolCalls, 'command')}. `
    + `The model read ${fmtInt((t.input || 0) + (t.cacheRead || 0))} tokens in all (${fmtInt(t.cacheRead)} from memory) and wrote ${fmtInt(t.output)}.`;
  $('up-compact-btn').disabled = state.busy || !(usage.messages || []).some((m) => m.role === 'assistant');
}

function openUsagePanel() {
  usage.open = true;
  $('usage-panel').hidden = false;
  $('usage').setAttribute('aria-expanded', 'true');
  renderUsagePanel();
  usage.req = chat.send({ type: 'get_messages' });
}
function closeUsagePanel() {
  usage.open = false;
  $('usage-panel').hidden = true;
  $('usage').setAttribute('aria-expanded', 'false');
}
$('usage').addEventListener('click', () => (usage.open ? closeUsagePanel() : openUsagePanel()));
document.addEventListener('keydown', (ev) => {
  if (ev.key !== 'Escape') return;
  if (usage.open) closeUsagePanel();
  if (histPanel.open) closeHistory();
});
document.addEventListener('click', (ev) => {
  if (usage.open && !ev.target.closest('#usage-panel, #usage')) closeUsagePanel();
  if (histPanel.open && !ev.target.closest('#history-panel, #history-btn')) closeHistory();
});
$('up-compact-btn').addEventListener('click', () => {
  $('up-compact-btn').disabled = true;
  chat.send({ type: 'compact' });
});
// ---------- Earlier conversations ----------
// Pi keeps each conversation in a file; the server lists them, and Pi reopens the one chosen.
const histPanel = { open: false };

function shortDate(iso, secs) {
  const d = iso ? new Date(iso) : new Date(secs * 1000);
  if (Number.isNaN(d.getTime())) return '';
  const today = new Date().toDateString() === d.toDateString();
  return today
    ? `today ${d.toLocaleTimeString([], { hour: '2-digit', minute: '2-digit' })}`
    : d.toLocaleString([], { day: 'numeric', month: 'short', hour: '2-digit', minute: '2-digit' });
}

async function loadHistory() {
  const list = $('history-list');
  list.replaceChildren(el('li', 'hist-note', 'Loading…'));
  let items;
  try { items = await api(`/api/projects/${encodeURIComponent(state.current)}/sessions`); }
  catch (e) { list.replaceChildren(el('li', 'hist-note bad', `Could not list them: ${e.message}`)); return; }
  list.replaceChildren();
  if (!items.length) { list.append(el('li', 'hist-note', 'No conversation yet.')); return; }
  for (const it of items) {
    const li = el('li');
    const b = el('button', 'hist-item');
    b.type = 'button';
    const current = it.file === state.sessionFile;
    b.append(el('span', 'hist-title', it.name || it.first || '(no text)'),
      el('span', 'hist-meta', `${shortDate(it.started, it.modified)} · ${plural(it.messages, 'message')}${current ? ' · open now' : ''}`));
    if (current) b.classList.add('current');
    b.disabled = current || state.busy;
    if (state.busy && !current) b.title = 'Wait until the agent has finished';
    b.addEventListener('click', () => {
      closeHistory();
      sysLine('Opening an earlier conversation…');
      chat.send({ type: 'switch_session', session: it.file });
    });
    li.append(b);
    list.append(li);
  }
}
function openHistory() {
  if (!state.current) return;
  histPanel.open = true;
  $('history-panel').hidden = false;
  $('history-btn').setAttribute('aria-expanded', 'true');
  loadHistory();
}
function closeHistory() {
  histPanel.open = false;
  $('history-panel').hidden = true;
  $('history-btn').setAttribute('aria-expanded', 'false');
}
$('history-btn').addEventListener('click', () => (histPanel.open ? closeHistory() : openHistory()));
$('history-new').addEventListener('click', () => {
  closeHistory();
  chat.send({ type: 'new_session' });
});

function setComposer(on) {
  $('input').disabled = !on;
  $('send-btn').disabled = !on;
  $('new-conv-btn').disabled = !on;
  $('history-btn').disabled = !on;
  $('think-select').disabled = !on;
  if (!on) closeHistory();
}

$('composer').addEventListener('submit', (ev) => {
  ev.preventDefault();
  const text = $('input').value;
  if (!text.trim()) return;
  const cmd = { type: 'prompt', message: text };
  if (state.busy) cmd.streamingBehavior = 'followUp';
  if (chat.send(cmd)) $('input').value = '';
});
$('input').addEventListener('keydown', (ev) => {
  if (ev.key === 'Enter' && !ev.shiftKey && !ev.isComposing) { ev.preventDefault(); $('composer').requestSubmit(); }
});
$('stop-btn').addEventListener('click', () => chat.send({ type: 'abort' }));
$('new-conv-btn').addEventListener('click', () => {
  if (confirm('Start a new conversation? The current one stays in the agent\'s sessions.')) chat.send({ type: 'new_session' });
});

// ---------- Tabs ----------
let activeTab = 'files';
for (const t of document.querySelectorAll('.tab')) {
  t.addEventListener('click', () => showTab(t.dataset.tab));
}
function showTab(name) {
  activeTab = name;
  for (const t of document.querySelectorAll('.tab')) t.classList.toggle('active', t.dataset.tab === name);
  for (const b of document.querySelectorAll('.tab-body')) b.classList.toggle('active', b.id === 'tab-' + name);
  if (name === 'terminal' && state.current) { term.connect(state.current); setTimeout(() => term.fit(), 50); }
  if (name === 'files' && state.current) loadFiles(state.filesPath);
}
$('menu-btn').addEventListener('click', () => document.body.classList.toggle('menu-open'));

// ---------- Side panel: hide, show, resize ----------
// On wide screens the panel is a column the person can hide or resize (kept in this browser);
// on narrow ones it opens over the conversation.
const wideScreen = window.matchMedia('(min-width: 1001px)');
const prefs = {
  get(k) { try { return localStorage.getItem(k); } catch (_) { return null; } },
  set(k, v) {
    try { if (v === null) localStorage.removeItem(k); else localStorage.setItem(k, String(v)); } catch (_) { /* not kept */ }
  },
};
const layoutEl = document.querySelector('.layout');
function showPanel(show) {
  if (wideScreen.matches) {
    document.body.classList.toggle('panel-hidden', !show);
    prefs.set('llmbox-panel-hidden', show ? null : '1');
  } else {
    document.body.classList.toggle('panel-open', show);
  }
}
const panelShown = () => (wideScreen.matches
  ? !document.body.classList.contains('panel-hidden')
  : document.body.classList.contains('panel-open'));
$('panel-btn').addEventListener('click', () => showPanel(!panelShown()));
if (prefs.get('llmbox-panel-hidden')) document.body.classList.add('panel-hidden');

// The width is a share of the page, so it follows when the window changes size.
function setPanelShare(pct) {
  if (pct === null) { layoutEl.style.removeProperty('--panel-w'); return; }
  layoutEl.style.setProperty('--panel-w', pct.toFixed(1) + '%');
}
function clampPanelShare(px) {
  const total = layoutEl.clientWidth;
  const sidebar = $('sidebar').offsetWidth;
  const max = Math.min(0.7 * total, total - sidebar - 320);  // the chat keeps 320 px
  return (100 * Math.max(260, Math.min(max, px))) / total;
}
const savedShare = Number(prefs.get('llmbox-panel-width'));
if (savedShare > 0 && savedShare < 90) setPanelShare(savedShare);
const resizer = $('panel-resize');
resizer.addEventListener('pointerdown', (ev) => {
  if (ev.button !== 0) return;
  ev.preventDefault();
  resizer.setPointerCapture(ev.pointerId);
  document.body.classList.add('resizing');
  let share = null;
  const move = (e) => {
    share = clampPanelShare(layoutEl.getBoundingClientRect().right - e.clientX);
    setPanelShare(share);
  };
  const done = () => {
    resizer.removeEventListener('pointermove', move);
    resizer.removeEventListener('pointerup', done);
    resizer.removeEventListener('pointercancel', done);
    document.body.classList.remove('resizing');
    if (share !== null) prefs.set('llmbox-panel-width', share.toFixed(1));
  };
  resizer.addEventListener('pointermove', move);
  resizer.addEventListener('pointerup', done);
  resizer.addEventListener('pointercancel', done);
});
resizer.addEventListener('dblclick', () => { setPanelShare(null); prefs.set('llmbox-panel-width', null); });

// ---------- Files ----------
function relativePath(p) {
  let s = String(p);
  if (s.startsWith('/work/')) s = s.slice(6);
  return s.replace(/^\.?\/+/, '');
}
function joinPath(dir, name) { return dir ? dir + '/' + name : name; }
function viewUrl(path) {
  if (!state.viewBase) return null;
  return state.viewBase + path.split('/').map(encodeURIComponent).join('/');
}

async function loadFiles(path) {
  if (!state.current) return;
  const project = state.current;
  let data;
  try { data = await api(`/api/projects/${encodeURIComponent(project)}/files?path=${encodeURIComponent(path)}`); }
  catch (e) { $('file-list').replaceChildren(el('li', null, 'Cannot list: ' + e.message)); return; }
  if (project !== state.current) return;
  state.filesPath = data.path ?? path;
  $('files-path').textContent = '/' + state.filesPath;
  const list = $('file-list');
  list.replaceChildren();
  const entries = (data.entries || []).slice().sort((a, b) => (b.dir - a.dir) || a.name.localeCompare(b.name));
  if (!entries.length) list.append(el('li', 'fsize', 'Empty folder'));
  for (const e of entries) {
    const li = el('li', e.dir ? 'dir' : 'file');
    li.append(el('span', 'fname', e.dir ? e.name + '/' : e.name));
    if (!e.dir) li.append(el('span', 'fsize', humanSize(e.size)));
    li.addEventListener('click', () => {
      const p = joinPath(state.filesPath, e.name);
      if (e.dir) { $('file-view').hidden = true; loadFiles(p); }
      else if (/\.html?$/i.test(e.name)) openPreview(p);
      else showFile(p, e.size);
    });
    list.append(li);
  }
}
function humanSize(n) {
  if (n == null) return '';
  if (n < 1024) return n + ' B';
  if (n < 1048576) return (n / 1024).toFixed(1) + ' KB';
  return (n / 1048576).toFixed(1) + ' MB';
}
async function showFile(path, size) {
  const view = $('file-view');
  view.hidden = false;
  if (size > 2 * 1048576) { view.textContent = `${path}: ${humanSize(size)}, too large to show here.`; return; }
  const url = viewUrl(path);
  if (!url) { view.textContent = 'No view address for this project.'; return; }
  try {
    const res = await fetch(url, { credentials: 'omit' });
    if (!res.ok) throw new Error(res.status + ' ' + res.statusText);
    const buf = new Uint8Array(await res.arrayBuffer());
    const sample = buf.subarray(0, 4096);
    if (sample.includes(0)) { view.textContent = `${path}: binary file (${humanSize(buf.length)}).`; return; }
    view.textContent = new TextDecoder().decode(buf);
  } catch (e) { view.textContent = 'Cannot read: ' + e.message; }
}
$('files-up').addEventListener('click', () => {
  const p = state.filesPath.split('/').slice(0, -1).join('/');
  $('file-view').hidden = true;
  loadFiles(p);
});
$('files-refresh').addEventListener('click', () => loadFiles(state.filesPath));

// ---------- Preview ----------
function openPreview(path) {
  $('preview-path').value = path;
  loadPreview();
  showTab('preview');
  showPanel(true);
}
function loadPreview() {
  const path = relativePath($('preview-path').value.trim() || 'index.html');
  const url = viewUrl(path);
  if (!url) return;
  // A changing query string makes the browser fetch the page again instead of using its cache.
  $('preview-frame').src = url + (url.includes('?') ? '&' : '?') + '_=' + Date.now();
  $('preview-frame').hidden = false;
  $('preview-empty').hidden = true;
}
// An empty frame would be a white block in a dark theme: show a note in the page's colours.
function clearPreview() {
  $('preview-frame').removeAttribute('src');
  $('preview-frame').hidden = true;
  $('preview-empty').hidden = false;
}
$('preview-bar').addEventListener('submit', (ev) => { ev.preventDefault(); loadPreview(); });
$('preview-reload').addEventListener('click', loadPreview);

// ---------- Terminal ----------
const term = {
  xt: null,
  fitAddon: null,
  ws: null,
  project: null,
  enc: new TextEncoder(),

  ensure() {
    if (this.xt) return;
    this.xt = new Terminal({
      cursorBlink: true,
      fontFamily: 'ui-monospace, SFMono-Regular, Menlo, Consolas, "DejaVu Sans Mono", monospace',
      fontSize: 13,
      scrollback: 5000,
    });
    this.fitAddon = new FitAddon.FitAddon();
    this.xt.loadAddon(this.fitAddon);
    this.xt.open($('terminal'));
    this.xt.onData((d) => this.sendBytes(this.enc.encode(d)));
    this.xt.onBinary((d) => {
      const b = new Uint8Array(d.length);
      for (let i = 0; i < d.length; i++) b[i] = d.charCodeAt(i) & 0xff;
      this.sendBytes(b);
    });
    this.xt.onResize(({ cols, rows }) => this.sendResize(cols, rows));
    new ResizeObserver(() => this.fit()).observe($('terminal'));
  },
  sendBytes(b) { if (this.ws && this.ws.readyState === WebSocket.OPEN) this.ws.send(b); },
  sendResize(cols, rows) {
    if (this.ws && this.ws.readyState === WebSocket.OPEN) this.ws.send(JSON.stringify({ type: 'resize', cols, rows }));
  },
  fit() {
    if (!this.xt || activeTab !== 'terminal') return;
    const box = $('terminal');
    if (!box.offsetWidth || !box.offsetHeight) return;
    try { this.fitAddon.fit(); } catch (_) { /* hidden */ }
  },
  connect(project) {
    this.ensure();
    if (this.project === project && this.ws && this.ws.readyState <= WebSocket.OPEN) return;
    this.disconnect();
    this.project = project;
    const ws = new WebSocket(wsUrl(`/api/projects/${encodeURIComponent(project)}/terminal`));
    ws.binaryType = 'arraybuffer';
    this.ws = ws;
    ws.onopen = () => {
      this.fit();
      this.sendResize(this.xt.cols, this.xt.rows);
      this.xt.focus();
    };
    ws.onmessage = (ev) => {
      if (typeof ev.data === 'string') this.xt.write(ev.data);
      else this.xt.write(new Uint8Array(ev.data));
    };
    ws.onclose = () => {
      if (this.ws !== ws) return;
      this.ws = null;
      this.xt.write('\r\n\x1b[2m[terminal closed — click the Terminal tab to reconnect]\x1b[0m\r\n');
    };
  },
  disconnect() {
    if (this.ws) { this.ws.onclose = null; this.ws.close(); this.ws = null; }
    this.project = null;
  },
  reset() {
    this.disconnect();
    if (this.xt) this.xt.reset();
  },
};
window.addEventListener('resize', () => term.fit());

// ---------- Start ----------
(async function start() {
  await Promise.all([loadProjects(), loadModels()]);
  const wanted = decodeURIComponent(location.hash.slice(1));
  if (wanted && state.projects.some((p) => p.name === wanted)) selectProject(wanted);
  setInterval(loadProjects, 15000);
})();
