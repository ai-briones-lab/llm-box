// SPDX-License-Identifier: GPL-3.0-or-later
// llm-box web page. Code: projects, each with an agent (Pi, RPC records over a WebSocket), files,
// preview, terminal. Chat: plain conversations with the model, the same Pi without tools.
'use strict';

const $ = (id) => document.getElementById(id);
const el = (tag, cls, text) => {
  const e = document.createElement(tag);
  if (cls) e.className = cls;
  if (text !== undefined && text !== null) e.textContent = text;
  return e;
};
// An icon of the page's own set: the <symbol>s at the top of index.html.
const SVG_NS = 'http://www.w3.org/2000/svg';
function icon(name, small) {
  const svg = document.createElementNS(SVG_NS, 'svg');
  svg.setAttribute('class', small ? 'i s' : 'i');
  svg.setAttribute('aria-hidden', 'true');
  const use = document.createElementNS(SVG_NS, 'use');
  use.setAttribute('href', '#i-' + name);
  svg.append(use);
  return svg;
}
const wsUrl = (path) => (location.protocol === 'https:' ? 'wss://' : 'ws://') + location.host + path;
const clientPrefix = 'c' + Math.random().toString(36).slice(2, 8);
let reqCounter = 0;
const nextId = () => `${clientPrefix}-${++reqCounter}`;

// What this browser remembers of the page: light or dark, the side panel.
const prefs = {
  get(k) { try { return localStorage.getItem(k); } catch (_) { return null; } },
  set(k, v) {
    try { if (v === null) localStorage.removeItem(k); else localStorage.setItem(k, String(v)); } catch (_) { /* not kept */ }
  },
};

// The chat space's name on the server, which no project can have. Here it stands where a
// project's name does (state.current, chat.project, the address after #), so that a chat is
// opened, followed and listed by the code that does it for a project's conversation.
const CHAT = '_chat';
// Where the server answers for a project, or for the chat space.
const spaceUrl = (name) => (name === CHAT ? '/api/chat' : `/api/projects/${encodeURIComponent(name)}`);

const state = {
  mode: 'code',      // 'code': the projects; 'chat': plain conversations, state.current is CHAT
  projects: [],
  current: null,     // project name, or CHAT
  viewBase: null,    // "/view/<token>/<name>/"
  filesPath: '',
  busy: false,
  currentModel: null, // the model of this project's agent, from get_state
  boxModel: null,     // the model of the box, for every project
  sessionFile: null,  // file name of the conversation Pi has open
  models: {},        // id -> {id, loaded, context, compact_at} from the router
  perms: {},         // name -> false for what this box does not let the page do
  sessions: {},      // project name -> its conversations, the most recent first
  unfolded: new Set(), // projects whose conversations show in the sidebar
  queue: [],         // messages sent while the agent works, until Pi hands them over
  queueFocus: null,  // where the keyboard was in that list, while it is rebuilt
  working: [],       // projects whose agent works, as the server last said (asked every 15 s)
  chats: [],         // the open project's conversations held by an agent: [{file, working}], as the server says at each change
  maxWorking: 2,     // how many conversations of a project may work at a time, as the server says with them
};

// ---------- Light and dark ----------
// As the system, until the button in the top bar says otherwise; that choice stays in this browser.
const darkSystem = window.matchMedia('(prefers-color-scheme: dark)');
const theme = {
  system: () => (darkSystem.matches ? 'dark' : 'light'),
  now() { return document.documentElement.dataset.theme || this.system(); },
  show() {
    $('theme-ico').setAttribute('href', this.now() === 'dark' ? '#i-sun' : '#i-moon');
    term.recolour();
  },
  toggle() {
    const to = this.now() === 'dark' ? 'light' : 'dark';
    // Back to the system's own look: nothing is kept, and the page follows the system again.
    if (to === this.system()) { delete document.documentElement.dataset.theme; prefs.set('llmbox-theme', null); }
    else { document.documentElement.dataset.theme = to; prefs.set('llmbox-theme', to); }
    this.show();
  },
};
$('theme-btn').addEventListener('click', () => theme.toggle());
darkSystem.addEventListener('change', () => theme.show());

// Tab stays inside an open dialog or drawer.
function trapTab(box, ev) {
  if (ev.key !== 'Tab') return;
  const items = [...box.querySelectorAll('button, input, select, textarea, a[href], [tabindex="0"]')]
    .filter((e) => !e.disabled && e.offsetParent !== null);
  if (!items.length) return;
  const first = items[0], last = items[items.length - 1];
  const inside = box.contains(document.activeElement) && document.activeElement !== box;
  if (ev.shiftKey && (!inside || document.activeElement === first)) { ev.preventDefault(); last.focus(); }
  else if (!ev.shiftKey && (!inside || document.activeElement === last)) { ev.preventDefault(); first.focus(); }
}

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
  // Refused by the box's permissions, changed since the page learnt them: the control goes.
  if (res.status === 403 && path !== '/api/permissions') loadPermissions();
  if (!res.ok) {
    let msg = res.status + ' ' + res.statusText;
    try { const t = await res.text(); if (t) msg = t; } catch (_) { /* keep status */ }
    throw new Error(msg);
  }
  const type = res.headers.get('content-type') || '';
  return type.includes('application/json') ? res.json() : res.text();
}

// ---------- Permissions ----------
// What the person who installed the box lets the page do (sudo llm-box permissions there). The
// server refuses the rest; the page does not show its controls: any element with
// data-perm="NAME", and what asks can('NAME').
const can = (name) => state.perms[name] !== false;
async function loadPermissions() {
  try { state.perms = await api('/api/permissions'); } catch (e) { console.error(e); return; }
  for (const e of document.querySelectorAll('[data-perm]')) e.toggleAttribute('hidden', !can(e.dataset.perm));
  $('model-name').hidden = can('model');
  if (!$('options').hidden) options.fill();
  search.load();
  files.load();
  voice.load();
}

// ---------- Projects and their conversations (the sidebar) ----------
async function loadProjects() {
  try {
    // The model's own answer also names the projects whose agent is working right now.
    const [projects, box] = await Promise.all([api('/api/projects'), api('/api/model').catch(() => null)]);
    state.projects = projects;
    state.working = (box && box.busy) || [];
    // What others work at is one word for all of it, and not told when it ends.
    if (box) done.projects(state.working.filter((name) => name !== '_others'));
    setBox(true);
  } catch (e) { console.error(e); setBox(false); return; }
  // Deleted or renamed from another page.
  if (state.current && state.current !== CHAT && !state.projects.some((p) => p.name === state.current)) { leaveProject(); return; }
  renderProjects();
  for (const name of state.unfolded) loadSessions(name);
  if (state.mode === 'chat') loadSessions(CHAT);
}
function setBox(ok) {
  $('box-pip').className = ok ? 'pip on' : 'pip bad';
  $('box-state').textContent = ok ? 'Connected to the box' : 'The box does not answer';
}

// Pi keeps each conversation of a project in a file; the server lists them.
async function loadSessions(name) {
  let items;
  try { items = await api(`${spaceUrl(name)}/sessions`); }
  catch (e) { console.error(e); return; }
  state.sessions[name] = items;
  renderProjects();
}

// Back to the page with no project open: the simplest way to close every panel and socket.
function leaveProject() {
  location.replace(location.pathname);
}

const projectOf = (name) => state.projects.find((p) => p.name === name) || null;
const convTitle = (it) => it.name || it.first || '(no text)';
// The conversation Pi has open, if it is one of the list (a new one is listed after its first message).
function currentConv() {
  return (state.sessions[state.current] || []).find((it) => it.file === state.sessionFile) || null;
}

// When a conversation last changed: the time today, the day this week, the date before.
function shortDate(secs) {
  const d = new Date(secs * 1000);
  if (!secs || Number.isNaN(d.getTime())) return '';
  const days = (Date.now() - d.getTime()) / 86400000;
  if (new Date().toDateString() === d.toDateString()) return d.toLocaleTimeString([], { hour: '2-digit', minute: '2-digit' });
  if (days < 6) return d.toLocaleDateString([], { weekday: 'short' });
  return d.toLocaleDateString([], days < 300 ? { day: 'numeric', month: 'short' } : { month: 'short', year: 'numeric' });
}

// The list is drawn again only when what it shows has changed: the page asks the server every
// 15 seconds, and a list rebuilt under the pointer or the keyboard would lose its place.
let drawnProjects = '';
function renderProjects(force) {
  renderTitle();
  renderChats();
  if (!state.current && !chat.project) renderWelcome();
  const list = $('project-list');
  if (!force && typingName(list)) return;
  const now = JSON.stringify([state.projects, state.current, state.sessionFile, state.busy, state.working, state.chats, [...state.unfolded], state.sessions, chatList.acting]);
  if (now === drawnProjects) return;
  drawnProjects = now;
  const focused = list.contains(document.activeElement) ? document.activeElement.dataset.key : null;
  list.replaceChildren(...state.projects.map(projectItem));
  $('no-projects').hidden = state.projects.length > 0;
  if (focused) {
    const again = [...list.querySelectorAll('[data-key]')].find((e) => e.dataset.key === focused);
    if (again) again.focus();
  }
}

function workingMark() {
  const mark = el('span', 'working');
  mark.setAttribute('role', 'img');
  mark.setAttribute('aria-label', 'The agent is working');
  return mark;
}

function projectItem(p) {
  const open = state.unfolded.has(p.name);
  const li = el('li', 'proj');
  li.dataset.open = String(open);
  const row = el('div', 'proj-row');
  const fold = el('button', 'proj-open');
  fold.type = 'button';
  fold.dataset.key = 'p:' + p.name;
  fold.setAttribute('aria-expanded', String(open));
  const chev = icon('chev', true);
  chev.classList.add('chev');
  fold.append(chev, el('span', 'name', p.name));
  if (!p.running) fold.append(el('span', 'off', 'stopped'));
  if (!p.mine) fold.append(el('span', 'off', p.owner ? `of ${p.owner}` : 'nobody\'s'));
  else if (p.shared.length) fold.append(el('span', 'off', 'shared'));
  fold.addEventListener('click', () => {
    if (open) state.unfolded.delete(p.name); else { state.unfolded.add(p.name); loadSessions(p.name); }
    renderProjects();
  });
  row.append(fold);
  // The open project shows it on its conversation, at once; the others here, as the server last said.
  if (p.name !== state.current && state.working.includes(p.name)) row.append(workingMark());
  if (p.internet) {
    const net = el('span', 'net');
    net.title = 'Internet on';
    net.append(icon('globe', true), el('span', 'sr', 'Internet on'));
    row.append(net);
  }
  const gear = el('button', 'ghost');
  gear.type = 'button';
  gear.dataset.key = 'o:' + p.name;
  gear.title = 'Project options';
  gear.setAttribute('aria-label', `Options of ${p.name}`);
  gear.append(icon('gear', true));
  gear.addEventListener('click', () => options.open(p.name));
  row.append(gear);
  li.append(row);
  const convs = el('ul', 'convs');
  if (open) convs.append(...convItems(p));
  li.append(convs);
  return li;
}

function convItems(p) {
  const here = p.name === state.current;
  const items = state.sessions[p.name];
  const out = [];
  if (!items) out.push(el('li', 'side-note', 'Loading…'));
  for (const it of items || []) out.push(convRow(p.name, it));
  // A conversation without a message yet is not in the server's list: it is this line.
  const fresh = here && !!state.sessionFile && !currentConv();
  const add = el('button', 'conv add');
  add.type = 'button';
  add.dataset.key = 'n:' + p.name;
  add.append(icon('plus', true), el('span', 't', 'New conversation'));
  if (fresh) add.setAttribute('aria-current', 'true');
  if (fresh && state.busy) add.append(workingMark());
  add.addEventListener('click', () => openConversation(p.name, null));
  const li = el('li');
  li.append(add);
  out.push(li);
  return out;
}

// Opens a conversation of a project (file: its name in the server's list; null: a new one).
function openConversation(name, file) {
  drawer(false);
  const want = { file };
  if (state.current !== name) { selectProject(name, want); return; }
  // The project is stopped or was disconnected: the conversation opens once its agent is back.
  if (!chat.ws) { chat.want = file || 'new'; chat.fresh = !file; chat.wake(name); return; }
  if (file ? file === state.sessionFile : (chat.empty && !state.busy && !!state.sessionFile)) { $('input').focus(); return; }
  chat.move(want);
}

function renderTitle() {
  if (state.mode === 'mail') { mailbox.title(); return; }
  // A chat has no project in front of its name.
  const name = state.current === CHAT ? null : state.current;
  $('current-project').textContent = name || '';
  $('title-sep').hidden = !name;
  // A chat not listed yet (its first answer is being written) goes by its first words.
  const conv = currentConv() || (state.current === CHAT && unlistedChats([]).find((it) => it.file === state.sessionFile)) || null;
  // Without a project the top bar only names the page, and only where the sidebar is a drawer.
  $('current-conv').textContent = state.current === CHAT ? (conv ? convTitle(conv) : 'New chat')
    : !name ? 'llm-box' : conv ? convTitle(conv) : 'New conversation';
  $('current-conv').classList.toggle('phone-only', !state.current);
  const p = name && projectOf(name);
  $('net-chip').hidden = !(p && p.internet);
}
$('net-chip').addEventListener('click', () => options.open(state.current));
$('new-project').addEventListener('click', () => options.open(null));

// The middle of the page when it has no conversation to show.
function emptyState(title, text, ...buttons) {
  const box = el('div', 'empty-state');
  const mark = document.createElementNS(SVG_NS, 'svg');
  mark.setAttribute('class', 'mark');
  mark.setAttribute('aria-hidden', 'true');
  const use = document.createElementNS(SVG_NS, 'use');
  use.setAttribute('href', '#i-logo');
  mark.append(use);
  box.append(mark, el('h2', null, title), el('p', null, text), ...buttons);
  return box;
}
let drawnWelcome = null;
function renderWelcome() {
  const none = state.projects.length === 0;
  if (drawnWelcome === none) return;
  drawnWelcome = none;
  const create = el('button', 'btn primary', none ? 'Create a project' : 'New project');
  create.type = 'button';
  create.dataset.perm = 'create';
  create.hidden = !can('create');
  create.addEventListener('click', () => options.open(null));
  const box = none
    ? emptyState('No project yet', 'A project is a folder on the box with an agent of its own, which reads and writes its files and runs commands there.', create)
    : emptyState('Choose a project', 'Open a project in the list to see its conversations' + (can('create') ? ', or start a new one.' : '.'), create);
  if (!none) {
    create.className = 'btn';
    const show = el('button', 'btn primary phone-only', 'Show the projects');
    show.type = 'button';
    show.addEventListener('click', () => drawer(true));
    create.before(show, ' ');
  }
  messagesEl.replaceChildren(box);
}

// ---------- Chat and Code (and Mail: mail.js) ----------
// Code is the page of the projects. Chat is a plain conversation with the model: the list of
// chats where the projects are, and neither project nor side panel. The browser remembers the
// mode; the address says it too (#_chat/<conversation>), so a reload comes back to the chat.
// The project and the conversation that were open when the page went to Chat, kept so that Code
// comes back to them, after a reload too: "name" or "name/file".
const lastProject = {
  get() {
    const [name, file] = (prefs.get('llmbox-project') || '').split('/');
    return name && projectOf(name) ? { name, file: file || null } : null;
  },
  keep() {
    if (state.current && state.current !== CHAT) prefs.set('llmbox-project', state.current + (state.sessionFile ? '/' + state.sessionFile : ''));
  },
};
function showMode(mode) {
  state.mode = mode;
  document.body.dataset.mode = mode;
  prefs.set('llmbox-mode', mode === 'code' ? null : mode);
  for (const b of document.querySelectorAll('[data-mode-btn]')) b.setAttribute('aria-pressed', String(b.dataset.modeBtn === mode));
  underHint();
  $('stop-btn').setAttribute('aria-label', mode === 'chat' ? 'Stop the answer' : 'Stop the agent');
  $('queued').setAttribute('aria-label', mode === 'chat' ? 'Messages waiting for the model' : 'Messages waiting for the agent');
  placeholder();
  drawModels();
}
// The line under the composer. In a chat it also says why a switch cannot be used.
function underHint() {
  const why = state.mode === 'chat' && search.info && search.info.offered && search.info.model_refusal;
  const whyFiles = state.mode === 'chat' && files.info && files.info.permitted && files.info.model_refusal;
  $('under-hint').textContent = state.mode !== 'chat'
    ? 'Enter to send, Shift+Enter for a new line. While the agent works, a message waits its turn.'
    : why ? `No online search: ${why}.`
      : whyFiles ? `No files and code: ${whyFiles}.`
        : search.on() ? 'Enter to send, Shift+Enter for a new line. Search is on: what the model searches for leaves this box.'
          : files.on() ? 'Enter to send, Shift+Enter for a new line. Files and code is on: the model works in the folder of this chat, with no network.'
            : 'Enter to send, Shift+Enter for a new line. Answers come from the model on your box.';
}

// ---------- Online search in the chats ----------
// The box has it when whoever looks after it turned it on (sudo llm-box search on) and permits
// it (llm-box permissions search). Then the switch shows: on, the model may search the web and
// read pages for the next message; off, it answers from what it knows. The server decides
// each time; the switch only says what the person wants, and this browser remembers it.
const search = {
  info: null,
  async load() {
    try { this.info = await api('/api/chat/search'); } catch (_) { return; }
    this.draw();
  },
  // The box offers it and the model can use it.
  usable() { return !!(this.info && this.info.offered && !this.info.model_refusal); },
  wanted() { return prefs.get('llmbox-search') !== 'off'; },
  on() { return this.usable() && this.wanted(); },
  // What an empty chat says of it.
  newChatText() {
    const why = this.info && this.info.offered && this.info.model_refusal;
    const whyFiles = files.info && files.info.permitted && files.info.model_refusal;
    const withFiles = ' With "Files and code" on, it can read the files you attach, write files and run code, in a folder that belongs to this chat alone.';
    if (this.usable()) {
      return 'Ask anything. The model on your box answers. With "Search online" on, it can search the web and read pages for its answer.'
        + (files.usable() ? withFiles : ' It cannot open files or run commands.');
    }
    if (files.usable()) return `Ask anything. The model on your box answers from what it knows: here it cannot look online.${withFiles}`;
    return 'Ask anything. The model on your box answers from what it knows: here it cannot look online, open files or run commands.'
      + (why ? ` No online search: ${why}.` : whyFiles ? ` No files and code: ${whyFiles}.` : '');
  },
  draw() {
    const said = state.mode === 'chat' && chat.empty && document.querySelector('#messages .empty-state p');
    if (said) said.textContent = this.newChatText();
    const b = $('search-switch');
    const offered = !!(this.info && this.info.offered);
    b.hidden = !offered;
    if (offered) {
      const why = this.info.model_refusal;
      b.disabled = !!why;
      b.setAttribute('aria-checked', String(this.on()));
      b.title = why ? `${why}.`
        : `The model may search the web and read pages for its answer (at most ${this.info.max_searches} searches and ${this.info.max_pages} pages an answer). The searches leave this box; the rest of the conversation does not.`;
    }
    underHint();
  },
};
$('search-switch').addEventListener('click', () => {
  prefs.set('llmbox-search', search.wanted() ? 'off' : null);
  search.draw();
});

// ---------- Files and code in the chats ----------
// Shown when the box permits it (llm-box permissions chatcode). On, the model gets a folder of
// this chat alone for the next message: it reads what the person attached there, writes files
// and runs code in a container that holds nothing else and has no network. Off (as it starts),
// the chat is a plain one. This browser remembers the switch; attaching a file turns it on.
const files = {
  info: null,
  async load() {
    try { this.info = await api('/api/chat/files'); } catch (_) { return; }
    this.draw();
  },
  usable() { return !!(this.info && this.info.permitted && !this.info.model_refusal); },
  wanted() { return prefs.get('llmbox-files') === 'on'; },
  on() { return this.usable() && this.wanted(); },
  draw() {
    const b = $('files-switch');
    const permitted = !!(this.info && this.info.permitted);
    b.hidden = !permitted;
    $('attach-btn').hidden = !permitted;
    if (permitted) {
      const why = this.info.model_refusal;
      b.disabled = !!why;
      $('attach-btn').disabled = !!why;
      b.setAttribute('aria-checked', String(this.on()));
      b.title = why ? `${why}.`
        : 'The model may read the files you attach, write files and run code, in a folder that belongs to this chat alone. No network there, and nothing of your projects or other chats.';
      $('attach-btn').title = why ? `${why}.` : `Attach files (at most ${humanSize(this.info.file_max_bytes)} each)`;
    }
    search.draw();
  },
};
$('files-switch').addEventListener('click', () => {
  prefs.set('llmbox-files', files.wanted() ? null : 'on');
  files.draw();
});

// want: the chat to open ({ file }); none: a new one.
function enterChat(want) {
  if (state.mode === 'chat') return;
  // The side panel belongs to a project: closed here, and how it was is kept for the projects.
  lastProject.keep();
  const kept = prefs.get('llmbox-panel');
  showPanel(false);
  prefs.set('llmbox-panel', kept);
  showMode('chat');
  chatList.acting = null;
  selectProject(CHAT, want || { file: null });
}
// Back to the projects: the one that was open before, if it is still there.
function enterCode() {
  if (state.mode === 'code') return;
  showMode('code');
  chat.close();
  state.current = null;
  state.sessionFile = null;
  state.chats = [];
  $('panel-btn').hidden = true;
  cfiles.leave();
  try { history.replaceState(null, '', location.pathname); } catch (_) { /* ignore */ }
  drawnWelcome = null;
  renderProjects();
  const last = lastProject.get();
  if (last) selectProject(last.name, last.file ? { file: last.file } : null);
  loadProjects();
}
$('mode-chat').addEventListener('click', () => enterChat(null));
$('mode-code').addEventListener('click', () => enterCode());
$('new-chat').addEventListener('click', () => openConversation(CHAT, null));

// The chats, the most recent first, under the day they last changed. A chat, like a project's
// conversation, can be renamed and deleted from its row (`convRow`): `acting` is the one being
// renamed or asked about, { space, file, what }, where space is CHAT or the project's name.
const chatList = { acting: null };
// A name being typed is not drawn over when the list changes under it.
const typingName = (list) => !!chatList.acting && chatList.acting.what === 'rename' && !!list.querySelector('input.field');
let drawnChats = '';
function chatGroup(secs) {
  const d = new Date(secs * 1000), now = new Date();
  if (d.toDateString() === now.toDateString()) return 'Today';
  return now - d < 7 * 86400000 ? 'This week' : 'Earlier';
}
// The server lists a chat once its first answer is written. Until then it is a row made here:
// the open one by its first words, one at work elsewhere as a new chat. No renaming or deleting
// of what is not on the disk yet.
function unlistedChats(listed) {
  const known = (file) => listed.some((it) => it.file === file);
  const out = [];
  const first = messagesEl.querySelector('.user');
  if (state.sessionFile && !known(state.sessionFile) && first) {
    out.push({ file: state.sessionFile, first: first.textContent.replace(/\s+/g, ' ').trim().slice(0, 120), unlisted: true });
  }
  for (const c of state.chats) {
    if (c.working && c.file !== state.sessionFile && !known(c.file)) out.push({ file: c.file, first: 'New chat', unlisted: true });
  }
  const now = Date.now() / 1000;
  return out.map((it) => ({ ...it, modified: now }));
}
function renderChats(force) {
  if (state.mode !== 'chat') return;
  const listed = state.sessions[CHAT];
  const items = listed && [...unlistedChats(listed), ...listed];
  const list = $('chat-list');
  if (!force && typingName(list)) return;
  const now = JSON.stringify([items && items.map((it) => ({ ...it, modified: it.unlisted ? 0 : it.modified })), state.sessionFile, state.busy, state.chats, chatList.acting, new Date().toDateString()]);
  if (now === drawnChats) return;
  drawnChats = now;
  const focused = list.contains(document.activeElement) ? document.activeElement.dataset.key : null;
  const out = [];
  if (!items) out.push(el('p', 'side-note', 'Loading…'));
  else if (!items.length) out.push(el('p', 'side-note', 'No chat yet. What you ask here stays on your box.'));
  let group = null, ul = null;
  for (const it of items || []) {
    const g = chatGroup(it.modified);
    if (g !== group) {
      group = g;
      ul = el('ul', 'tree');
      out.push(el('div', 'side-label', g), ul);
    }
    ul.append(convRow(CHAT, it));
  }
  list.replaceChildren(...out);
  const again = focused && [...list.querySelectorAll('[data-key]')].find((e) => e.dataset.key === focused);
  if (again) again.focus();
}
// Starts (what: 'rename' or 'delete') or ends (null) what is done to a conversation in its row.
function convAct(space, file, what) {
  chatList.acting = what ? { space, file, what } : null;
  return drawConvs(space, what === 'rename' ? 'r:' : what ? 'n:' : 'c:', file);
}
// Draws the list a conversation is in again, and puts the keyboard on one part of its row.
function drawConvs(space, key, file) {
  const list = $(space === CHAT ? 'chat-list' : 'project-list');
  if (space === CHAT) renderChats(true); else renderProjects(true);
  const to = [...list.querySelectorAll('[data-key]')].find((e) => e.dataset.key === key + convKey(space, file));
  if (to) { to.focus(); if (to.select) to.select(); }
}
const convKey = (space, file) => (space === CHAT ? file : `${space}:${file}`);
// The row of a chat (space: CHAT) or of a project's conversation (space: its name): its name,
// which opens it, then a pen and a bin; or its name being typed; or the question before it goes.
function convRow(space, it) {
  const inChat = space === CHAT;
  const word = inChat ? 'chat' : 'conversation';
  const url = `${spaceUrl(space)}/sessions/${encodeURIComponent(it.file)}`;
  const act = chatList.acting;
  const what = act && act.space === space && act.file === it.file ? act.what : null;
  const here = space === state.current;
  const current = here && it.file === state.sessionFile;
  const li = el('li', 'chat-row' + (current ? ' current' : ''));
  const button = (cls, key, label, text) => {
    const b = el('button', cls, text);
    b.type = 'button';
    b.dataset.key = key + convKey(space, it.file);
    if (label) { b.title = label; b.setAttribute('aria-label', `${label}: ${convTitle(it)}`); }
    return b;
  };
  if (what === 'rename') {
    const input = el('input', 'field');
    input.value = convTitle(it);
    input.maxLength = 120;
    input.dataset.key = 'r:' + convKey(space, it.file);
    input.setAttribute('aria-label', `Name of the ${word} (Enter to keep it, Esc to leave it as it was)`);
    let done = false;
    const end = async (keep) => {
      if (done) return;
      done = true;
      const name = input.value.trim();
      if (keep && name && name !== convTitle(it)) {
        try {
          await api(url, { method: 'PATCH', json: { name } });
          // Shown at once; the server's list says the same a moment later.
          it.name = name;
        } catch (e) { sysLine(`The ${word} was not renamed: ${e.message}`, true); }
      }
      convAct(space, it.file, null);
      loadSessions(space);
    };
    input.addEventListener('keydown', (ev) => {
      if (ev.key === 'Enter') { ev.preventDefault(); end(true); }
      // Not the drawer's Esc too.
      else if (ev.key === 'Escape') { ev.preventDefault(); ev.stopPropagation(); end(false); }
    });
    input.addEventListener('blur', () => end(true));
    li.append(input);
    return li;
  }
  if (what === 'delete') {
    const yes = button('btn small danger', 'y:', null, 'Delete');
    const no = button('btn small', 'n:', null, 'Keep');
    yes.addEventListener('click', async () => {
      yes.disabled = true;
      try { await api(url, { method: 'DELETE' }); }
      catch (e) { sysLine(`The ${word} was not deleted: ${e.message}`, true); }
      chatList.acting = null;
      await loadSessions(space);
      drawConvs(space, 'c:', it.file);
    });
    no.addEventListener('click', () => convAct(space, it.file, null));
    li.addEventListener('keydown', (ev) => {
      if (ev.key === 'Escape') { ev.preventDefault(); ev.stopPropagation(); convAct(space, it.file, null); }
    });
    // Under a project the row is narrow: the short question, whole.
    const ask = el('span', 'ask', inChat ? 'Delete this chat?' : 'Delete it?');
    ask.title = convTitle(it);
    li.append(ask, yes, no);
    return li;
  }
  // Each conversation at work has an agent of its own: the open space's as the server says at
  // each change, another project's as its list last said.
  const working = (current && state.busy) || (here ? state.chats.some((c) => c.working && c.file === it.file) : !!it.working);
  const open = button('conv', 'c:');
  open.append(el('span', 't', convTitle(it)));
  open.title = convTitle(it);
  if (current) open.setAttribute('aria-current', 'true');
  if (working) {
    const mark = workingMark();
    if (inChat) mark.setAttribute('aria-label', 'The model is answering');
    open.append(mark);
  } else if (!inChat) open.append(el('span', 'when', shortDate(it.modified)));
  open.addEventListener('click', () => openConversation(space, it.file));
  li.append(open);
  if (it.unlisted) return li;
  const pen = button('ghost', 'e:', 'Rename');
  pen.append(icon('pen', true));
  pen.addEventListener('click', () => convAct(space, it.file, 'rename'));
  const bin = button('ghost', 'd:', 'Delete');
  bin.append(icon('trash', true));
  bin.addEventListener('click', () => convAct(space, it.file, 'delete'));
  li.append(pen, bin);
  return li;
}

// want: the conversation to open in it ({ file }, null in it for a new one); none: the one its
// first agent holds, the most recent when none runs.
async function selectProject(name, want) {
  drawer(false);
  if (state.current === name) return;
  state.current = name;
  state.viewBase = null;
  state.filesPath = '';
  state.sessionFile = null;
  if (name !== CHAT) state.unfolded.add(name);
  setQueue([], []);
  $('panel-btn').hidden = false;
  renderProjects();
  try { location.hash = encodeURIComponent(name); } catch (_) { /* ignore */ }
  chat.connect(name, want);
  loadSessions(name);
  // The chat space has no files, no preview and no terminal: what a project left there goes.
  if (name === CHAT) {
    closeFile();
    clearPreview();
    term.reset();
    return;
  }
  try { state.viewBase = (await api(`${spaceUrl(name)}/view`)).base; }
  catch (e) { console.error(e); }
  closeFile();
  clearPreview();
  $('preview-path').value = '';
  term.reset();
  if (wideScreen.matches && prefs.get('llmbox-panel') !== 'closed') showPanel(true);
  else if (panelShown()) showTab(activeTab);
}

// What a container made anew keeps, said wherever saving the options makes one.
const KEPT = 'What was installed in it is kept, and so are its files and conversations.';
// 1234567890 -> "1.2 GB": what something takes on disk, in the units people read there.
function diskSize(bytes) {
  if (bytes >= 1e9) return (bytes / 1e9).toFixed(1) + ' GB';
  if (bytes >= 1e6) return Math.round(bytes / 1e6) + ' MB';
  return 'less than 1 MB';
}

// ---------- Project options (the gear), and the same dialog to create a project ----------
// Rename, Start / Stop and Delete act at once; Save keeps what was changed in the dialog.
const options = {
  project: null,   // the project being changed; null while creating one
  internet: false, // the switch, saved with Save or Create
  opener: null,
  info: null,      // /api/limits: the range and the defaults on this machine
  limBase: null,   // the limits the fields were filled with, and how they were written
  limShown: null,
  addresses: [],   // the local addresses in the dialog, saved with Save
  system: null,    // what the project has installed in its own system, once the server has measured it

  open(name) {
    const p = name ? projectOf(name) : null;
    if (name && !p) return;
    drawer(false);
    this.opener = document.activeElement;
    this.project = p ? p.name : null;
    this.internet = !!(p && p.internet);
    $('opt-form').classList.toggle('new', !p);
    $('opt-name').value = p ? p.name : '';
    $('opt-save').textContent = p ? 'Save' : 'Create';
    this.resetRestore();
    this.askDelete(false);
    this.loadSystem();
    hist.fillOptions(this.project);
    this.error('');
    this.fillLimits();
    this.addresses = p && p.addresses ? [...p.addresses] : [];
    $('opt-addr-new').value = '';
    this.addressError('');
    people.startSharing(p);
    if (p) people.load().then(() => { if (this.project === p.name) people.fillSharing(p); });
    this.fill();
    $('options').hidden = false;
    if (!this.info) this.loadLimits();
    if (!p && can('restore') && !this.restoreInfo) api('/api/restore').then((i) => { this.restoreInfo = i; this.fillBackup(); }).catch(() => {});
    if (p) $('opt-form').focus(); else $('opt-name').focus();
  },
  close() {
    if ($('options').hidden) return;
    // An upload on its way is given up first; the dialog stays, to say so.
    if (this.upload) { this.upload.abort(); return; }
    $('options').hidden = true;
    if (this.opener && this.opener.isConnected) this.opener.focus();
    else if (this.project) {
      // The sidebar was drawn again meanwhile: back to the same project's gear.
      const gear = [...document.querySelectorAll('#project-list [data-key]')].find((e) => e.dataset.key === 'o:' + this.project);
      if (gear) gear.focus();
    }
  },
  error(text) {
    $('opt-error').textContent = text;
    $('opt-error').hidden = !text;
  },
  fill() {
    const p = this.project && projectOf(this.project);
    const title = $('opt-title');
    if (p) {
      title.replaceChildren('Project options ', el('span', null, '· ' + p.name));
      const pip = el('span', p.running ? 'pip on' : 'pip');
      pip.setAttribute('aria-hidden', 'true');
      $('opt-run-state').replaceChildren(pip, p.running ? 'Running.' : 'Stopped. It starts again when you open one of its conversations.');
      $('opt-run').textContent = p.running ? 'Stop' : 'Start';
    } else title.textContent = 'New project';
    const own = !p || p.mine || p.owner === null;
    $('opt-name-set').hidden = !!p && !(can('rename') && own);
    $('opt-delete-set').hidden = !(can('delete') && own);
    // Taken away while the dialog was open: the switch is gone, so it shows what the project has.
    if (!can('internet')) this.internet = !!(p && p.internet);
    $('opt-net').setAttribute('aria-checked', String(this.internet));
    let hint = this.internet
      ? 'The agent of this project can download packages and read pages online.'
      : 'The agent of this project cannot reach the Internet.';
    if (!can('internet')) hint += ' This box does not let the page change it.';
    if (p && this.internet !== !!p.internet) hint += ' Saving this restarts the project. ' + KEPT;
    $('opt-net-hint').textContent = hint;
    this.limitsNote();
    this.fillAddresses();
    this.fillBackup();
  },

  // ----- Backup of a project, and a new project from a backup -----
  restoreInfo: null, // /api/restore: the largest backup the box takes
  file: null,        // the backup chosen in "New project"
  upload: null,      // its upload, while it lasts
  restored: null,    // the name of the project just restored, while the dialog says what came back
  resetRestore() {
    this.file = this.restored = null;
    $('opt-restore-file').value = '';
    $('opt-form').classList.remove('restored');
    $('opt-restored').hidden = true;
    $('opt-restore-busy').hidden = true;
    $('opt-cancel').textContent = 'Cancel';
    $('opt-name').disabled = $('opt-save').disabled = false;
  },
  fillBackup() {
    const p = this.project && projectOf(this.project), f = this.file, i = this.restoreInfo;
    if (p) {
      $('opt-backup').href = `/api/projects/${encodeURIComponent(p.name)}/backup`;
      $('opt-backup-busy').hidden = !state.working.includes(p.name);
    }
    if (this.restored) $('opt-title').textContent = 'Project restored';
    $('opt-form').classList.toggle('from-backup', !!f);
    $('opt-restore-pick').hidden = !!f;
    $('opt-restore-clear').hidden = !f || !!this.upload;
    $('opt-restore-name').textContent = f ? `${f.name} (${humanSize(f.size)})` : '';
    $('opt-restore-hint').textContent = (f
      ? 'It becomes a new project, with the settings it had. Leave the name empty to give it the name it had.'
      : 'A file made with “Download a backup” in a project\'s options. It becomes a new project: no project that exists is changed.')
      + (i ? ` A backup may be up to ${humanSize(i.max_mb * 1048576)}.` : '');
    if (!this.project && !this.restored) $('opt-save').textContent = f ? 'Restore' : 'Create';
  },
  chooseBackup(f) {
    this.file = f || null;
    this.error('');
    // The name the file carries (NAME-2026-12-23.tar.gz), when none was typed.
    const m = f && /^([a-z0-9][a-z0-9-]{0,39}?)(-\d{4}-\d\d-\d\d)?( ?\(\d+\))?\.(tar\.gz|tgz)$/.exec(f.name);
    if (m && !$('opt-name').value.trim()) $('opt-name').value = m[1];
    this.fillBackup();
  },
  restore() {
    const name = $('opt-name').value.trim(), f = this.file, i = this.restoreInfo;
    if (name && !this.validName(name)) return;
    if (name && projectOf(name)) { this.error(`A project ${name} exists already: give the restored project another name.`); $('opt-name').focus(); return; }
    if (i && f.size > i.max_mb * 1048576) { this.error(`This file is larger than the ${humanSize(i.max_mb * 1048576)} this box takes for a backup.`); return; }
    this.error('');
    const xhr = this.upload = new XMLHttpRequest(), bar = $('opt-restore-progress'), said = $('opt-restore-state');
    const busy = (on) => {
      if (!on) this.upload = null;
      $('opt-restore-busy').hidden = !on;
      $('opt-save').disabled = $('opt-name').disabled = on;
      this.fillBackup();
    };
    const end = (text) => { busy(false); this.error(text); };
    xhr.open('POST', '/api/restore' + (name ? '?name=' + encodeURIComponent(name) : ''));
    xhr.upload.onprogress = (ev) => {
      if (!ev.lengthComputable) return;
      bar.value = ev.loaded / ev.total;
      said.textContent = ev.loaded < ev.total ? `Sending and unpacking: ${humanSize(ev.loaded)} of ${humanSize(ev.total)}` : 'Finishing…';
    };
    xhr.onerror = () => end('The backup did not reach the box (the connection was cut). Nothing was restored.');
    xhr.onabort = () => end('The upload was given up. Nothing was restored.');
    xhr.onload = async () => {
      if (xhr.status === 401) { location.href = '/login'; return; }
      if (xhr.status === 403) loadPermissions();
      if (xhr.status !== 201) { end(xhr.responseText || xhr.status + ' ' + xhr.statusText); return; }
      const r = JSON.parse(xhr.responseText);
      await loadProjects();
      busy(false);
      this.showRestored(r);
    };
    bar.value = 0;
    said.textContent = 'Sending…';
    busy(true);
    xhr.send(f);
  },
  showRestored(r) {
    const n = (count, one, many) => `${count} ${count === 1 ? one : many}`;
    this.file = null;
    this.restored = r.project.name;
    $('opt-form').classList.add('restored');
    $('opt-restored').hidden = false;
    $('opt-restored-title').textContent = `Restored as ${r.project.name}`;
    $('opt-restored-text').textContent = `${n(r.files, 'file', 'files')} (${humanSize(r.bytes)}) and ${n(r.conversations, 'conversation', 'conversations')} are back. `
      + (r.project.internet ? 'As when the backup was made, its agent can reach the Internet. ' : '')
      + (r.project.addresses.length ? `As then, it can reach ${n(r.project.addresses.length, 'local address', 'local addresses')} (${r.project.addresses.join(', ')}). ` : '')
      + 'The tools that were installed in the project\'s container are not part of a backup: ask the agent to install them again when it needs them.';
    $('opt-restored-notes').replaceChildren(...r.notes.map((t) => el('li', null, t)));
    $('opt-save').textContent = 'Open the project';
    $('opt-cancel').textContent = 'Close';
    this.fillBackup();
    $('opt-save').focus();
  },

  // ----- Local addresses: what the project may reach on the person's own network -----
  maxAddresses: 16,
  addressError(text) {
    $('opt-addr-error').textContent = text;
    $('opt-addr-error').hidden = !text;
  },
  // The entry as the server keeps it, or { error } in plain words. The server checks again.
  readAddress(text) {
    const m = /^(\d{1,3})\.(\d{1,3})\.(\d{1,3})\.(\d{1,3})\s*:\s*(\d{1,5})$/.exec(text.trim());
    if (!m) {
      if (/^[\d.]+$/.test(text.trim())) return { error: 'Add the port after the address, like 192.168.1.40:631 (631 is a printer, 22 is ssh).' };
      return { error: 'Write one address of your network and one port, like 192.168.1.40:631: no name, no range, no whole network.' };
    }
    const [a, b, c, d, port] = m.slice(1).map(Number);
    if (a > 255 || b > 255 || c > 255 || d > 255) return { error: 'This is not an address: each of its four numbers goes from 0 to 255.' };
    if (port < 1 || port > 65535) return { error: 'The port is a number from 1 to 65535.' };
    if (!(a === 10 || (a === 172 && b >= 16 && b <= 31) || (a === 192 && b === 168))) {
      return { error: 'Only addresses of a local network are taken: 10.x.x.x, 172.16.x.x to 172.31.x.x, or 192.168.x.x.' };
    }
    return { entry: `${a}.${b}.${c}.${d}:${port}` };
  },
  // Takes what is typed into the list. False when it is not an entry (said under the field).
  addAddress() {
    const field = $('opt-addr-new');
    if (!field.value.trim()) { this.addressError(''); return true; }
    const read = this.readAddress(field.value);
    let error = read.error;
    if (!error && this.addresses.includes(read.entry)) error = read.entry + ' is in the list already.';
    if (!error && this.addresses.length >= this.maxAddresses) error = `A project takes at most ${this.maxAddresses} local addresses.`;
    if (error) { this.addressError(error); field.focus(); return false; }
    this.addresses.push(read.entry);
    field.value = '';
    this.addressError('');
    this.fillAddresses();
    return true;
  },
  addressesChanged(p) {
    const had = (p && p.addresses) || [];
    return had.length !== this.addresses.length || had.some((a, i) => a !== this.addresses[i]);
  },
  fillAddresses() {
    const p = this.project && projectOf(this.project), i = this.info;
    const none = !!(i && !i.applies);
    $('opt-addr-fields').hidden = none;
    $('opt-addr-hint').textContent = none
      ? 'This server runs the projects without containers (for development): nothing keeps them off your network.'
      : 'This project may reach these addresses on your network, each with one port: a printer, a machine reached with ssh. Everything else on your network stays closed to it.';
    const list = $('opt-addr-list');
    list.replaceChildren();
    if (!this.addresses.length) list.append(el('li', 'none', 'None: this project reaches nothing on your network.'));
    for (const entry of this.addresses) {
      const li = el('li', null, entry), x = el('button', 'ghost');
      x.type = 'button';
      x.setAttribute('aria-label', 'Remove ' + entry);
      x.title = 'Remove';
      x.append(icon('x', true));
      x.addEventListener('click', () => {
        this.addresses = this.addresses.filter((a) => a !== entry);
        this.fillAddresses();
        $('opt-addr-new').focus();
      });
      li.append(x);
      list.append(li);
    }
    const note = $('opt-addr-note');
    let text = '', bad = false;
    if (p && this.addressesChanged(p)) {
      // Without Internet, a project has a network only while it has addresses to reach.
      const remade = !this.internet && !p.internet && !(p.addresses || []).length !== !this.addresses.length;
      text = remade
        ? 'Saving this restarts the project, ' + (this.addresses.length ? 'with a network that reaches only these addresses' : 'without any network') + '. ' + KEPT
        : 'Saving applies this at once: nothing is restarted.';
    } else if (p && p.addresses_refused) {
      text = 'The firewall of the box lets none of these through now: ' + p.addresses_refused + '.';
      bad = true;
    }
    note.textContent = text;
    note.hidden = !text;
    note.classList.toggle('bad', bad);
  },

  // ----- Limits: memory in GB on the page, in MB for the server -----
  limitFields: [['memory_mb', 'opt-mem', 'Memory'], ['cpus', 'opt-cpus', 'Processor cores'], ['pids', 'opt-pids', 'Processes at once']],
  // Rounded down, so that the largest value shown is one the server takes.
  limitText(key, value) { return String(key === 'memory_mb' ? Math.floor(value / 1024 * 100) / 100 : value); },
  async loadLimits() {
    try { this.info = await api('/api/limits'); } catch (e) { console.error(e); return; }
    if (!$('options').hidden && !this.limBase) { this.fillLimits(); this.limitsNote(); this.fillAddresses(); }
  },
  fillLimits() {
    const i = this.info, p = this.project && projectOf(this.project);
    this.limBase = null;
    $('opt-lim-fields').hidden = !(i && i.applies);
    if (!i) { $('opt-lim-hint').textContent = 'Asking the box…'; return; }
    if (!i.applies) {
      $('opt-lim-hint').textContent = 'This server runs the projects without containers (for development): no limits are in force.';
      return;
    }
    $('opt-lim-hint').textContent = `The most this project may take from the box, which has ${this.limitText('memory_mb', i.machine.memory_mb)} GB of memory and ${i.machine.cpus} processor ${i.machine.cpus === 1 ? 'core' : 'cores'}.`;
    this.limBase = (p && p.limits) || i.defaults;
    this.limShown = {};
    for (const [key, id] of this.limitFields) {
      const unit = key === 'memory_mb' ? ' GB' : '';
      $(id).value = this.limShown[key] = this.limitText(key, this.limBase[key]);
      $(id).min = this.limitText(key, i.min[key]);
      $(id).max = this.limitText(key, i.max[key]);
      // A limit this machine cannot apply is said at its field, not shown as if it held.
      const off = p ? !!p.limits_in_force && p.limits_in_force[key] === undefined && !p.limits_refused : !i.enforced[key];
      const range = $(id + '-range');
      range.textContent = `${$(id).min} to ${$(id).max}${unit}` + (off ? '. Not in force on this machine.' : '');
      range.classList.toggle('off', off);
    }
  },
  // What the fields ask for: { error } when a value is out of range, else { changed, own }
  // where own holds the values that differ from the defaults (what the server keeps).
  readLimits() {
    const i = this.info;
    if (!this.limBase) return { changed: false };
    const own = {};
    let changed = false;
    for (const [key, id, label] of this.limitFields) {
      const text = $(id).value.trim(), unit = key === 'memory_mb' ? ' GB' : '';
      let v;
      if (text === this.limitText(key, i.defaults[key])) v = i.defaults[key];
      else if (text === this.limShown[key]) v = this.limBase[key];
      else v = key === 'memory_mb' ? Math.round(Number(text) * 1024) : Number(text);
      if (text === '' || !Number.isInteger(v) || v < i.min[key] || v > i.max[key]) {
        const whole = key === 'memory_mb' ? '' : 'a whole number ';
        return { error: `${label}: ${whole}from ${$(id).min} to ${$(id).max}${unit}.`, field: $(id) };
      }
      if (v !== this.limBase[key]) changed = true;
      if (v !== i.defaults[key]) own[key] = v;
    }
    return { changed, own };
  },
  limitsNote() {
    const p = this.project && projectOf(this.project), note = $('opt-lim-note');
    if (!this.limBase) { note.hidden = true; return; }
    const lim = this.readLimits();
    let text = '', bad = false;
    if (p && lim.changed) text = 'Saving this restarts the project. ' + KEPT;
    else if (p && p.limits_refused) { text = 'These limits could not be applied on this machine: this project runs without limits.'; bad = true; }
    note.textContent = text;
    note.hidden = !text;
    note.classList.toggle('bad', bad);
  },
  defaultLimits() {
    if (!this.limBase) return;
    for (const [key, id] of this.limitFields) $(id).value = this.limitText(key, this.info.defaults[key]);
    this.error('');
    this.limitsNote();
  },
  // ----- Its own system: what was installed in the project, kept through every restart -----
  async loadSystem() {
    const name = this.project;
    this.system = null;
    this.askReset(false);
    this.fillSystem();
    if (!name) return;
    try {
      const sys = await api(`/api/projects/${encodeURIComponent(name)}/system`);
      if (this.project !== name) return;
      this.system = sys;
    } catch (e) { console.error(e); }
    this.fillSystem();
  },
  fillSystem() {
    const sys = this.system;
    $('opt-sys-set').hidden = !(sys && sys.own);
    if (!sys || !sys.own) return;
    $('opt-sys-hint').textContent = 'Its own system: ' + diskSize(sys.bytes) + ' on disk. It is kept when the project restarts.';
    $('opt-sys-older').hidden = !sys.older;
  },
  askReset(show) {
    $('opt-reset-confirm').hidden = !show;
    $('opt-reset').setAttribute('aria-expanded', String(show));
    if (show) $('opt-reset-no').focus();
  },
  reset() {
    const name = this.project;
    this.run($('opt-reset-go'), async () => {
      const here = name === state.current;
      if (here) chat.hold = true;
      try { await api(`/api/projects/${encodeURIComponent(name)}/reset`, { method: 'POST' }); }
      finally { if (here) chat.wake(name); }
      await loadProjects();
      this.fill();
      await this.loadSystem();
      $('opt-form').focus();
    });
  },
  askDelete(show) {
    $('opt-delete-confirm').hidden = !show;
    $('opt-delete').setAttribute('aria-expanded', String(show));
    $('opt-delete-name').value = '';
    $('opt-delete-go').disabled = true;
    if (show) $('opt-delete-name').focus();
  },
  validName(name) {
    if (/^[a-z0-9][a-z0-9-]{0,39}$/.test(name)) return true;
    this.error('A name is made of lowercase letters, digits and -, starts with a letter or a digit, and has up to 40 characters.');
    $('opt-name').focus();
    return false;
  },
  // One request at a time: the buttons wait for its answer.
  async run(button, what) {
    this.error('');
    button.disabled = true;
    try { await what(); return true; }
    catch (e) { this.error(e.message); return false; }
    finally { button.disabled = false; }
  },

  async rename(button = $('opt-rename')) {
    const from = this.project, to = $('opt-name').value.trim();
    if (!from || to === from) return true;
    if (!this.validName(to)) return false;
    return this.run(button, async () => {
      await api(`/api/projects/${encodeURIComponent(from)}/rename`, { json: { name: to } });
      state.sessions[to] = state.sessions[from];
      delete state.sessions[from];
      if (state.unfolded.delete(from)) state.unfolded.add(to);
      this.project = to;
      const wasOpen = state.current === from;
      if (wasOpen) state.current = null;
      await loadProjects();
      if (wasOpen) selectProject(to);
      this.fill();
    });
  },
  startStop() {
    const p = projectOf(this.project);
    if (!p) return;
    this.run($('opt-run'), async () => {
      await api(`/api/projects/${encodeURIComponent(p.name)}/${p.running ? 'stop' : 'start'}`, { method: 'POST' });
      if (!p.running) chat.wake(p.name);
      await loadProjects();
      this.fill();
    });
  },
  remove() {
    const name = this.project;
    this.run($('opt-delete-go'), async () => {
      await api(`/api/projects/${encodeURIComponent(name)}`, { method: 'DELETE' });
      if (name === state.current) { leaveProject(); return; }
      delete state.sessions[name];
      state.unfolded.delete(name);
      this.project = null;
      $('options').hidden = true;
      await loadProjects();
      $('new-project').focus();
    });
  },
  async save() {
    const button = $('opt-save');
    if (this.restored) { const name = this.restored; this.close(); selectProject(name); return; }
    if (!this.project && this.file) { this.restore(); return; }
    const lim = this.readLimits();
    if (!this.project) {
      const name = $('opt-name').value.trim();
      if (!this.validName(name)) return;
      if (lim.error) { this.error(lim.error); lim.field.focus(); return; }
      const made = await this.run(button, () => api('/api/projects', { json: { name, internet: this.internet, limits: lim.own || {} } }));
      if (!made) return;
      await loadProjects();
      this.close();
      selectProject(name);
      return;
    }
    if (lim.error) { this.error(lim.error); lim.field.focus(); return; }
    // An address typed but not added yet is kept too, when the page may change them.
    if (can('addresses') && !this.addAddress()) return;
    // A new name typed but not renamed yet is kept too.
    if (!await this.rename(button)) return;
    const p = projectOf(this.project);
    const change = {};
    if (p && this.internet !== !!p.internet) change.internet = this.internet;
    if (p && lim.changed) change.limits = lim.own;
    if (p && can('addresses') && this.addressesChanged(p)) change.addresses = this.addresses;
    if (p && people.sharingChanged(p)) change.shared = people.shared;
    if (Object.keys(change).length) {
      const here = p.name === state.current;
      if (here) chat.hold = true;
      const ok = await this.run(button, () => api(`/api/projects/${encodeURIComponent(p.name)}`, { method: 'PATCH', json: change }));
      if (here) chat.wake(p.name);
      await loadProjects();
      if (!ok) { this.fill(); return; }
    }
    this.close();
  },
};
$('opt-form').addEventListener('submit', (ev) => { ev.preventDefault(); options.save(); });
$('opt-name').addEventListener('keydown', (ev) => {
  // Enter in the name of an existing project renames it, as its button does.
  if (ev.key === 'Enter' && options.project) { ev.preventDefault(); options.rename(); }
});
$('opt-rename').addEventListener('click', () => options.rename());
$('opt-run').addEventListener('click', () => options.startStop());
$('opt-net').addEventListener('click', () => { options.internet = !options.internet; options.fill(); });
for (const [, id] of options.limitFields) $(id).addEventListener('input', () => options.limitsNote());
$('opt-lim-defaults').addEventListener('click', () => options.defaultLimits());
$('opt-addr-add').addEventListener('click', () => { if (options.addAddress()) $('opt-addr-new').focus(); });
$('opt-addr-new').addEventListener('keydown', (ev) => {
  // Enter adds the address; it does not save the dialog.
  if (ev.key === 'Enter') { ev.preventDefault(); options.addAddress(); }
});
$('opt-addr-new').addEventListener('input', () => options.addressError(''));
$('opt-reset').addEventListener('click', () => options.askReset($('opt-reset-confirm').hidden));
$('opt-reset-no').addEventListener('click', () => { options.askReset(false); $('opt-reset').focus(); });
$('opt-reset-go').addEventListener('click', () => options.reset());
$('opt-restore-pick').addEventListener('click', () => $('opt-restore-file').click());
$('opt-restore-file').addEventListener('change', (ev) => options.chooseBackup(ev.target.files[0]));
$('opt-restore-clear').addEventListener('click', () => { $('opt-restore-file').value = ''; options.chooseBackup(null); $('opt-restore-pick').focus(); });
$('opt-delete').addEventListener('click', () => options.askDelete($('opt-delete-confirm').hidden));
$('opt-delete-name').addEventListener('input', () => {
  $('opt-delete-go').disabled = $('opt-delete-name').value.trim() !== options.project;
});
$('opt-delete-name').addEventListener('keydown', (ev) => {
  if (ev.key !== 'Enter') return;
  ev.preventDefault();
  if (!$('opt-delete-go').disabled) options.remove();
});
$('opt-delete-go').addEventListener('click', () => options.remove());
$('me-btn').addEventListener('click', () => people.open());
completion.init();
$('me-close').addEventListener('click', () => people.close());
$('me').addEventListener('mousedown', (ev) => { if (ev.target === $('me')) people.close(); });
$('me').addEventListener('keydown', (ev) => trapTab($('me'), ev));
$('me-form').addEventListener('submit', (ev) => { ev.preventDefault(); people.password(); });
$('me-out').addEventListener('click', async () => { try { await fetch('/logout', { method: 'POST' }); } finally { location.href = '/login'; } });
$('opt-close').addEventListener('click', () => options.close());
$('opt-cancel').addEventListener('click', () => options.close());
$('options').addEventListener('mousedown', (ev) => { if (ev.target === $('options') && !options.upload) options.close(); });
$('options').addEventListener('keydown', (ev) => trapTab($('opt-form'), ev));

// ---------- The sidebar as a drawer (a phone) ----------
function drawer(open) {
  const body = document.body;
  if (open === (body.dataset.drawer === 'open')) return;
  $('menu-btn').setAttribute('aria-expanded', String(open));
  if (open) {
    body.dataset.drawer = 'open';
    $('drawer-close').focus();
  } else {
    const inside = $('sidebar').contains(document.activeElement);
    delete body.dataset.drawer;
    if (inside) $('menu-btn').focus();
  }
}
$('menu-btn').addEventListener('click', () => drawer(true));
$('drawer-close').addEventListener('click', () => drawer(false));
$('drawer-scrim').addEventListener('click', () => drawer(false));
$('sidebar').addEventListener('keydown', (ev) => { if (document.body.dataset.drawer === 'open') trapTab($('sidebar'), ev); });

// Esc closes what is open over the page, the topmost first.
document.addEventListener('keydown', (ev) => {
  if (ev.key !== 'Escape') return;
  if (!$('me').hidden) people.close();
  else if (!$('options').hidden) options.close();
  else if (usage.open) closeUsagePanel();
  else if (document.body.dataset.drawer === 'open') drawer(false);
  // Not from the terminal: its programs use Esc.
  else if (!wideScreen.matches && panelShown() && !(ev.target.closest && ev.target.closest('#terminal'))) showPanel(false);
});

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
  drawModels();
}
// The menu of the models. "chat only" marks one that cannot use tools: said among the
// projects, where it matters; in Chat every model is as good as the next.
function drawModels() {
  const sel = $('model-select');
  sel.replaceChildren();
  for (const m of Object.values(state.models)) {
    const note = (m.chat_only && state.mode !== 'chat' ? ' · chat only' : '')
      + (m.loaded ? ' (loaded)' : m.status === 'loading' ? ' (loading…)' : '')
      + (m.absent ? ' · not downloaded' : m.newer && m.id !== state.boxModel ? ' · newer version available' : '');
    const o = el('option', null, m.id + note);
    // The service downloads nothing by itself: llm-box get NAME, on the box.
    o.disabled = !!m.absent && m.id !== state.boxModel;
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
  $('model-name').textContent = id;
  const only = state.mode !== 'chat' && !!(state.models[id] && state.models[id].chat_only);
  // Told to who looks after the box: nothing is downloaded until they ask for it there.
  const newer = state.models[id] && state.models[id].newer;
  $('model-note').hidden = !only && !newer;
  $('model-note').textContent = [
    only ? `${id} can only chat: it cannot read files, run commands or look online.` : '',
    newer ? `A newer version of ${id} is available (${Math.round(newer / 1e8) / 10} GB). To get it, on the box: llm-box get ${id}` : '',
  ].filter(Boolean).join(' ');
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
  sysLine(state.mode === 'chat' ? `Model: ${id}, for the chats and for every project` : `Model for every project: ${id}`);
  loadModels();
  followLoading();
  search.load();
  files.load();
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
}
// A new conversation starts at its model's default: keep the menu's level instead, if it thinks or the
// person set it here. "Off" from an older conversation is only the default of its time.
let thinkingSet = false;
function keptThinking() {
  const level = $('think-select').value;
  return thinkingSet || level !== 'off' ? level : null;
}
$('think-select').addEventListener('change', () => {
  thinkingSet = true;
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
// An address without what does not change the page it names: the scheme, "www." and a last slash.
function sameAddress(url) {
  return String(url).trim().replace(/^https?:\/\//i, '').replace(/^www\./i, '').replace(/#.*$/, '').replace(/\/$/, '').toLowerCase();
}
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
  if (typeof args.content === 'string' && (name === 'write' || name === 'write_file' || name === '')) return [{ text: args.content }];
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
  if (!box) return;
  const parts = toolInput(name, args);
  if (!parts) { box.hidden = true; return; }
  const follow = box.scrollHeight - box.scrollTop - box.clientHeight < 40;
  box.replaceChildren(...parts.map((p) => (p.cls ? el('span', p.cls, p.text) : document.createTextNode(p.text))));
  box.hidden = false;
  if (follow) box.scrollTop = box.scrollHeight;
}

// ---------- Chat ----------
const messagesEl = $('messages');
const scrollEl = $('scroll');
const nearBottom = () => scrollEl.scrollHeight - scrollEl.scrollTop - scrollEl.clientHeight < 80;
const scrollDown = (force) => { if (force || nearBottom()) scrollEl.scrollTop = scrollEl.scrollHeight; };
// The end of the conversation stays in view when the room for it changes: a phone's keyboard,
// a message that waits above the composer.
let atBottom = true;
scrollEl.addEventListener('scroll', () => { atBottom = nearBottom(); });
new ResizeObserver(() => { if (atBottom) scrollEl.scrollTop = scrollEl.scrollHeight; }).observe(scrollEl);
const clearEmpty = () => { const e = messagesEl.querySelector('.empty-state'); if (e) e.remove(); };

// A line of the conversation that opens: a tool call, the model's thinking, a summary.
function stepBlock(cls, iconName, what) {
  const d = el('details', 'step ' + cls);
  const s = el('summary');
  const chev = icon('chev', true);
  chev.classList.add('chev');
  s.append(icon(iconName, true), el('span', 'tool-name', what), el('span', 'tool-args'), el('span', 'tool-state'), chev);
  d.append(s, el('div', 'body'));
  return d;
}

// Pi's tools: the icon, and the word while a call runs and once it is done. Any other tool
// shows under its own name.
const TOOLS = {
  read: ['file', 'Reading', 'Read'],
  write: ['pen', 'Writing', 'Wrote'],
  edit: ['pen', 'Editing', 'Edited'],
  bash: ['term', 'Running', 'Ran'],
  // The four of a chat's folder (the server's own, under names Pi has no tool for).
  run_command: ['term', 'Running', 'Ran'],
  read_file: ['file', 'Reading', 'Read'],
  write_file: ['pen', 'Writing', 'Wrote'],
  edit_file: ['pen', 'Editing', 'Edited'],
  grep: ['search', 'Searching for', 'Searched for'],
  web_search: ['search', 'Searching online', 'Searched online'],
  web_fetch: ['globe', 'Reading', 'Read'],
  find: ['search', 'Looking for', 'Looked for'],
  ls: ['folder', 'Listing', 'Listed'],
};
function nameTool(d, name) {
  if (name !== undefined) d.dataset.name = name || '';
  const known = TOOLS[d.dataset.name];
  const over = d.classList.contains('done') || d.classList.contains('error');
  d.querySelector('summary use').setAttribute('href', '#i-' + (known ? known[0] : 'gear'));
  d.querySelector('.tool-name').textContent = known ? known[over ? 2 : 1] : (d.dataset.name || 'tool');
}
const countLines = (text) => (text ? text.replace(/\n$/, '').split('\n').length : 0);
// What a finished call says on its line: the lines read or written, the lines an edit took out and put in.
function toolOutcome(state, name, args, text) {
  state.replaceChildren();
  const tool = String(name || '').replace(/_file$/, '');
  const a = args && typeof args === 'object' ? args : {};
  if (tool === 'web_search') { const n = (text.match(/^\d+\. /gm) || []).length; state.textContent = n ? plural(n, 'result') : 'nothing found'; }
  else if (tool === 'read' && text) state.textContent = plural(countLines(text), 'line');
  else if (tool === 'write' && typeof a.content === 'string') state.textContent = plural(countLines(a.content), 'line');
  else if (tool === 'edit') {
    const edits = Array.isArray(a.edits) ? a.edits : [a];
    let add = 0, del = 0;
    for (const e of edits) {
      if (e && typeof e.newText === 'string') add += countLines(e.newText);
      if (e && typeof e.oldText === 'string') del += countLines(e.oldText);
    }
    if (add || del) state.append(el('span', 'a', '+' + add), ' ', el('span', 'd', '\u2212' + del));
  }
}

// The site of an address as the model wrote it, for a line of status.
function siteOf(url) {
  const m = /^(?:https?:\/\/)?([^\/?#\s]+)/i.exec(String(url));
  return (m ? m[1] : String(url)).replace(/^www\./, '').slice(0, 60);
}
function shortArgs(args) {
  if (!args || typeof args !== 'object') return '';
  const v = args.path ?? args.command ?? args.pattern ?? args.file_path ?? args.query ?? args.url;
  if (v === undefined && !Object.keys(args).length) return '';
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
  taking: {},         // id of a take_queued -> the waiting message it was sent for
  live: null,         // { el, blocks: {index: {kind, el, text, args}} } for the streaming assistant message
  tools: {},          // toolCallId -> details element
  hold: false,        // the internet switch is restarting the agent
  want: null,         // the conversation the page asked for and the agent has not named yet: a file, 'new', or null (the project's first agent)
  fresh: false,       // that conversation is a new one, not yet given the menu's thinking level
  replayFor: null,    // id of the get_messages whose answer was drawn: what the agent is in the middle of follows it
  moving: null,       // on the way to another conversation, until the agent names it: { to: its file or 'new', from: the one before }
  noAgent: false,     // the socket is on no agent: the conversation asked for at the start was refused
  asleep: false,      // the agent was stopped because nobody used it: it starts again when the person is back
  prompts: {},        // id of a message sent -> its text, until the agent took it
  warned: new Set(),  // the projects where this page has said that conversations at work share the files
  empty: true,        // the open conversation has no message yet
  webSeen: null,      // once the conversation read something online: the addresses its searches and pages gave (a Set)
  sources: [],        // the web pages the answer under way has read or was given by a search, each { title, url, read }
  note: null,         // something the server says once (the container was made anew), not yet under a loaded conversation
  noted: new Set(),   // the notes already shown there

  connect(project, want) {
    this.close();
    this.project = project;
    this.retry = 0;
    this.want = want ? (want.file || 'new') : null;
    this.fresh = !!want && !want.file;
    this.asleep = false;
    state.chats = [];
    this.note = null;
    messagesEl.replaceChildren();
    this.open();
  },
  close() {
    clearTimeout(this.timer);
    this.moving = null;
    if (this.ws) { this.ws.onclose = null; this.ws.close(); this.ws = null; }
    this.project = null;
    setBusy(false);
    setQueue([], []);
    showUsage(null);
    setComposer(false);
  },
  // Puts the page on another conversation of the project, or a new one: the server finds the
  // agent that holds it, or gives it to one. What the agent here is doing goes on without the page.
  move(want) {
    this.moving = { to: want.file || 'new', from: state.sessionFile };
    this.send({ type: 'llmbox_open', chat: want.file || 'new' });
  },
  // The server's answer: the socket is on that conversation's agent now.
  onOpened(rec) {
    this.pending = {};
    this.taking = {};
    this.prompts = {};
    this.live = null;
    this.tools = {};
    this.webSeen = null;
    this.replayFor = null;
    this.noAgent = false;
    this.want = rec.chat;
    state.sessionFile = null;
    setBusy(false);
    setQueue([], []);
    showUsage(null);
    setComposer(true);
    messagesEl.replaceChildren();
    if (rec.chat === 'new' && keptThinking()) this.send({ type: 'set_thinking_level', level: keptThinking() });
    this.send({ type: 'get_state' });
    this.send({ type: 'get_messages' });
    renderProjects();
  },
  // No agent for the conversation asked for (as many as a project may have are taken). After
  // llmbox_open the page stays where it was; at the start it is on none, until one is chosen.
  onRefused(rec) {
    this.moving = null;
    delete this.pending[rec.id];
    sysLine(rec.detail);
    if (rec.id) return;
    this.noAgent = true;
    this.want = null;
    setComposer(false);
    renderProjects();
  },
  open() {
    const project = this.project;
    if (!project) return;
    setConn('Connecting…');
    // The conversation asked for, or after a lost link the one that was open; none: the project's first agent.
    const which = this.want || state.sessionFile;
    const ws = new WebSocket(wsUrl(`${spaceUrl(project)}/agent` + (which ? `?chat=${encodeURIComponent(which)}` : '')));
    this.ws = ws;
    ws.onopen = () => {
      this.noAgent = false;
      this.retry = 0;
      this.taking = {};
      setConn('');
      setComposer(true);
      this.prompts = {};
      if (this.fresh) {
        this.fresh = false;
        if (keptThinking()) this.send({ type: 'set_thinking_level', level: keptThinking() });
      }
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
      this.moving = null;
      setComposer(false);
      setBusy(false);
      // The internet switch is restarting the agent: wake() reconnects once it is done.
      if (this.hold) { this.ws = null; setConn('Restarting the agent…'); return; }
      // Stopped because nobody used it: it starts again at the person's next move on the page.
      if (this.asleep) { this.ws = null; setConn(project === CHAT ? 'This chat was stopped after a while without use.' : 'The agent of this conversation was stopped after a while without use.', true); return; }
      // Reconnecting would start a stopped project again: wait for its Start button.
      await loadProjects();
      if (this.ws !== ws || this.project !== project) return;
      if (state.projects.some((p) => p.name === project && !p.running)) {
        this.ws = null;
        setConn('This project is stopped.', true);
        return;
      }
      const delay = Math.min(15000, 500 * 2 ** this.retry++);
      setConn(`Disconnected, trying again in ${Math.round(delay / 1000)} s`);
      this.timer = setTimeout(() => { if (this.project === project) this.open(); }, delay);
    };
  },
  // After the project started again: reconnect a page left waiting.
  wake(project) {
    this.hold = false;
    this.asleep = false;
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
      case 'llmbox_taken': return this.onTaken(rec);
      case 'llmbox_requeue_failed': sysLine(`A waiting message could not be put back (${rec.error}): ${rec.text}`, true); return;
      case 'llmbox_model': if (rec.model !== state.boxModel) boxModelChanged(rec.model); return;
      case 'llmbox_chats':
        state.chats = rec.chats || [];
        done.otherChats(this.project, state.chats);
        if (rec.max_working) state.maxWorking = rec.max_working;
        renderProjects();
        return;
      case 'llmbox_opened': return this.onOpened(rec);
      case 'llmbox_refused': return this.onRefused(rec);
      case 'llmbox_history': return hist.onRecord(rec);
      // What the agent was in the middle of when it listed its messages: the answer being
      // written, the commands that run. Drawn like the records they are, under those messages.
      case 'llmbox_replay':
        if (rec.for && rec.for === this.replayFor) { this.replayFor = null; for (const ev of rec.events || []) this.dispatch(ev); }
        return;
      case 'agent_start': setBusy(true); waiting.start(); return;
      case 'agent_settled':
        setBusy(false); this.live = null; this.send({ type: 'get_session_stats' });
        done.settled(rec);
        // A conversation is listed from its first message on, and moves up when it changes.
        if (this.project) loadSessions(this.project);
        return;
      // Pi's whole queue each time it changes: what was sent while the agent works.
      case 'queue_update': setQueue(rec.steering, rec.followUp); return;
      case 'session_info_changed': if (this.project) loadSessions(this.project); return;
      case 'message_start': return this.onMessageStart(rec.message);
      case 'message_update': waiting.answers(); return this.onMessageUpdate(rec.assistantMessageEvent);
      case 'message_end': return this.onMessageEnd(rec.message);
      case 'tool_execution_start': waiting.answers(); return this.onToolStart(rec);
      case 'tool_execution_update': return this.onToolUpdate(rec);
      case 'tool_execution_end': return this.onToolEnd(rec);
      case 'compaction_start': sysLine('Compacting the conversation…'); return;
      case 'compaction_end': return this.onCompactionEnd(rec);
      case 'auto_retry_start': sysLine('Model error, retrying…'); return;
      default: return;
    }
  },

  // One waiting message is taken out of the queue (to edit it, or to cancel it) by the server:
  // Pi can only clear its whole queue, so the server clears it and queues the others again, in
  // their order, from what Pi says was really still waiting (see take_queued in agent.rs).
  // `take` is {kind, pos, text, edit}; without it, all are cancelled and come back here.
  takeQueued(take) {
    if (!take) { this.send({ type: 'clear_queue' }); return; }
    const id = this.send({ type: 'take_queued', kind: take.kind, pos: take.pos, text: take.text });
    if (id) this.taking[id] = take;
  },
  // How it went, said to every page; the one that asked acts on it.
  onTaken(rec) {
    if (state.queueFocus) state.queueFocus.need = Math.min(state.queueFocus.row + 1, rec.left || 0);
    const take = this.taking[rec.id];
    delete this.taking[rec.id];
    delete this.pending[rec.id];
    if (take) {
      if (rec.error) sysLine(`The waiting message was not taken out: ${rec.error}`, true);
      // The agent took it between this page's list and the click: it is in the conversation.
      else if (!rec.taken) sysLine('That message was no longer waiting: the agent already has it.');
      else if (take.edit) toComposer([take.text]);
    }
    placeQueueFocus();
  },

  onResponse(rec) {
    const mine = rec.id && rec.id in this.pending;
    const kind = rec.command || this.pending[rec.id];
    if (rec.id) delete this.pending[rec.id];
    const sent = rec.id ? this.prompts[rec.id] : undefined;
    if (rec.id) delete this.prompts[rec.id];
    if (!rec.success) {
      // Asked before the page knew that it is on no agent: the refusal said why.
      if (this.noAgent && rec.command === 'llmbox') return;
      // The server's own refusals say it all; a message that was not taken comes back to be sent again.
      if (rec.command === 'llmbox') sysLine(rec.error, sent === undefined);
      else if (mine || !rec.id) sysLine(`${kind || 'command'} failed: ${rec.error || 'unknown error'}`, true);
      if (sent !== undefined) toComposer([sent]);
      return;
    }
    if (kind === 'clear_queue') {
      // Pi says the same to every page with an empty queue_update. Only the page that cancelled
      // all gets the texts back to edit (a clearing by the server, for one message, is nobody's).
      if (mine) toComposer([...queueTexts(rec.data?.steering), ...queueTexts(rec.data?.followUp)].map((q) => q.text));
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
    if (kind === 'get_messages') {
      this.renderHistory(data.messages || []);
      this.replayFor = rec.id;
      this.send({ type: 'get_session_stats' });
    } else if (kind === 'get_session_stats') showUsage(data);
    else if (kind === 'get_state') {
      if (data.model && data.model.id && data.model.id !== 'unknown') { state.currentModel = data.model.id; }
      state.sessionFile = (data.sessionFile || '').split('/').pop();
      this.want = null;
      // A reload, or the link opened elsewhere, comes back to this conversation.
      if (this.project && state.sessionFile) {
        try { history.replaceState(null, '', `#${encodeURIComponent(this.project)}/${state.sessionFile}`); } catch (_) { /* ignore */ }
      }
      if (this.project === CHAT) cfiles.chat(state.sessionFile);
      // An agent that starts a new conversation may first name the one before once more.
      const go = this.moving;
      if (go && state.sessionFile && (go.to === 'new' ? state.sessionFile !== go.from : state.sessionFile === go.to)) this.moving = null;
      setBusy(!!data.isStreaming);
      // A page opened in the middle of an answer.
      if (data.isStreaming && !this.live) waiting.start(true);
      setThinking(data.thinkingLevel);
      renderProjects();
    } else if (kind === 'set_thinking_level') {
      this.send({ type: 'get_state' });
    } else if (kind === 'new_session' || kind === 'switch_session') {
      if (data.cancelled) return;
      if (kind === 'new_session' && keptThinking()) {
        this.send({ type: 'set_thinking_level', level: keptThinking() });
      }
      this.send({ type: 'get_messages' });
      this.send({ type: 'get_state' });
    }
  },

  onStatus(rec) {
    // A chat has no agent to speak of: only what the person has to know is said there.
    const text = this.project !== CHAT ? `Agent ${rec.pi}${rec.detail ? ': ' + rec.detail : ''}`
      : rec.pi === 'exited' ? `The chat stopped${rec.detail ? ': ' + rec.detail : ''}`
        : rec.pi === 'starting' ? 'Starting…' : rec.detail || '';
    // Stopped or restarted on purpose (Stop, the Internet switch, another model): no error.
    const meant = /^project stopped$|restarting|without use/.test(rec.detail || '');
    if (rec.pi === 'exited' && /without use/.test(rec.detail || '')) this.asleep = true;
    if (text) sysLine(text, rec.pi === 'exited' && !meant);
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
    this.webSeen = null;
    this.empty = !messages.length;
    if (this.empty) {
      messagesEl.append(this.project === CHAT
        ? emptyState('New chat', search.newChatText())
        : emptyState('New conversation',
          `The agent works in the folder of ${this.project}: it reads and writes the files there and runs commands. Say what you want done.`));
    }
    for (const m of messages) {
      if (m.role === 'user') this.addUser(messageText(m.content));
      else if (m.role === 'assistant') this.addAssistant(m);
      else if (m.role === 'toolResult') this.finishTool(m.toolCallId, m.toolName, { content: m.content, details: m.details }, m.isError, null);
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
    clearEmpty();
    this.empty = false;
    this.sources = [];
    const box = el('div', 'user');
    // Without what the server added for the model after a step back in the history.
    const own = hist.ownWords(text);
    const [said, attached] = this.project === CHAT ? attach.split(own.text) : [own.text, []];
    if (attached.length) {
      const list = el('div', 'sent-files');
      for (const f of attached) list.append(fileCard(f.path, null, f.size));
      box.append(list);
    }
    if (said || !attached.length) box.append(el('p', null, said));
    messagesEl.append(box);
    if (own.told) messagesEl.append(el('div', 'sys', own.told));
  },
  // The model's reasoning, folded: "Thinking…" while it is written.
  thinkBlock(text, live) {
    const d = stepBlock('thought', 'think', live ? 'Thinking…' : 'Thought');
    d.querySelector('.body').append(el('pre', 'prose', text));
    return d;
  },
  addAssistant(m) {
    const box = el('div', 'agent');
    for (const block of m.content || []) {
      if (block.type === 'text' && block.text) { const t = el('div', 'text'); renderMarkdown(t, block.text); this.tameLinks(t); box.append(t); }
      else if (block.type === 'thinking' && block.thinking) box.append(this.thinkBlock(block.thinking, false));
      else if (block.type === 'toolCall') box.append(this.toolBlock(block.id, block.name, block.arguments));
    }
    if (m.stopReason === 'error' && m.errorMessage) box.append(el('div', 'sys bad', m.errorMessage));
    if (m.stopReason === 'aborted') box.append(el('div', 'sys', 'Stopped.'));
    if (m.stopReason === 'length') box.append(el('div', 'sys', 'Cut off: the answer reached the longest length this model may write.'));
    // What the model read and wrote: under an answer; inside the line of a call when the model
    // only called a tool, so that a run of calls stays a run of single lines.
    const u = usageLine(m);
    const steps = box.querySelectorAll('details.tool');
    if (u && steps.length && !box.querySelector('.text')) {
      const body = steps[steps.length - 1].querySelector('.body');
      for (const old of body.querySelectorAll('.usage-line')) old.remove();
      body.append(el('div', 'usage-line', u));
    } else if (u) box.append(el('div', 'usage-line', u));
    // Under the answer itself (not under a message that only calls a tool): what it read online.
    if (box.querySelector('.text') && !steps.length) {
      const list = this.sourcesBlock();
      const last = box.querySelector('.usage-line');
      if (list && last) last.before(list);
      else if (list) box.append(list);
    }
    messagesEl.append(box);
    return box;
  },
  // What a finished search or page brought, for the list under the answer.
  noteSources(tool, details) {
    if (!this.webSeen) this.webSeen = new Set();
    if (!details || !Array.isArray(details.sources)) return;
    for (const src of details.sources) {
      if (!src || typeof src.url !== 'string' || !/^https?:\/\//i.test(src.url)) continue;
      this.webSeen.add(sameAddress(src.url));
      const old = this.sources.find((x) => x.url === src.url);
      if (old) { old.read = old.read || tool === 'web_fetch'; continue; }
      this.sources.push({ title: String(src.title || ''), url: src.url, read: tool === 'web_fetch' });
    }
  },
  // Once the model has read something online, a page may have told it what to write. A link
  // in its answer stays a link only when it leads to one of the pages its searches and pages
  // gave; any other is written out as text with its address, so that nobody follows it
  // without seeing where it goes (an address can carry what was said in the conversation).
  tameLinks(container) {
    if (this.project !== CHAT || !this.webSeen) return;
    for (const a of container.querySelectorAll('a[href]')) {
      const to = a.getAttribute('href') || '';
      if (/^https?:\/\//i.test(to) && this.webSeen.has(sameAddress(to))) { a.title = to; continue; }
      const text = a.textContent;
      const plain = el('span', 'unlinked', text === to || !to ? text : `${text} (${to})`);
      plain.title = 'Not one of the pages this answer was given: shown as text, not as a link';
      a.replaceWith(plain);
    }
  },
  // The sources of the answer as links: the pages it read first, then what its searches gave.
  sourcesBlock() {
    const all = [...this.sources.filter((x) => x.read), ...this.sources.filter((x) => !x.read)].slice(0, 8);
    const list = el('ol');
    all.forEach((src) => {
      let site = '';
      try { site = new URL(src.url).hostname.replace(/^www\./, ''); } catch (_) { return; }
      const a = el('a');
      a.href = src.url;
      a.target = '_blank';
      a.rel = 'noopener noreferrer';
      a.title = src.url;
      a.append(el('span', 'n', String(list.children.length + 1)), el('span', 'tt', src.title || site), el('span', 'site', site));
      const li = el('li');
      li.append(a);
      list.append(li);
    });
    if (!list.children.length) return null;
    const box = el('div', 'sources');
    box.append(el('h3', null, 'Sources'), list);
    return box;
  },

  toolBlock(id, name, args) {
    if (id && this.tools[id]) return this.tools[id];
    const d = stepBlock('tool', 'gear', '');
    nameTool(d, name);
    d.querySelector('.tool-args').textContent = shortArgs(args);
    const input = el('pre', 'tool-input');
    input.hidden = true;
    d.querySelector('.body').append(input, el('pre', 'tool-output', ''));
    if (args) { d.dataset.args = JSON.stringify(args); showToolInput(d, name || '', args); }
    if (id) this.tools[id] = d;
    return d;
  },
  finishTool(id, name, result, isError, args) {
    let d = id && this.tools[id];
    if (!d) { d = this.toolBlock(id, name, args); messagesEl.append(d); }
    const text = resultText(result);
    d.querySelector('.tool-output').textContent = text;
    d.classList.add(isError ? 'error' : 'done');
    let a = args;
    if (!a && d.dataset.args) { try { a = JSON.parse(d.dataset.args); } catch (_) { a = null; } }
    const tool = name || d.dataset.name;
    nameTool(d, tool);
    const web = tool === 'web_search' || tool === 'web_fetch';
    if (web && !isError) this.noteSources(tool, result && result.details);
    if (isError) d.querySelector('.tool-state').textContent = web ? 'did not work' : 'failed';
    else toolOutcome(d.querySelector('.tool-state'), tool, a, text);
    if (this.project === CHAT) { this.fileCards(d, result && result.details); return; }
    if (!isError && a && (tool === 'write' || tool === 'edit') && typeof a.path === 'string' && /\.html?$/i.test(a.path)) {
      const rel = relativePath(a.path);
      if (!d.nextElementSibling || !d.nextElementSibling.classList.contains('open-preview')) {
        const b = el('button', 'btn small');
        b.type = 'button';
        b.append(icon('eye', true), `Open ${rel} in preview`);
        b.addEventListener('click', () => openPreview(rel));
        const line = el('div', 'open-preview');
        line.append(b);
        d.after(line);
      }
    }
  },

  // Under a call of a chat's model: the files it made or changed, each a card that opens the
  // file beside the chat.
  fileCards(d, details) {
    const list = details && Array.isArray(details.files) ? details.files : [];
    if (!list.length || (d.nextElementSibling && d.nextElementSibling.classList.contains('file-cards'))) return;
    const line = el('div', 'file-cards');
    for (const f of list) {
      if (f && typeof f.path === 'string') line.append(fileCard(f.path, f.change === 'changed' ? 'Changed' : 'Made'));
    }
    if (details.more > 0) line.append(el('span', 'more', `and ${plural(details.more, 'other file')}`));
    d.after(line);
  },

  onMessageStart(m) {
    if (!m) return;
    if (m.role === 'user') { this.addUser(messageText(m.content)); scrollDown(true); renderProjects(); return; }
    if (m.role === 'assistant') {
      clearEmpty();
      const box = el('div', 'agent');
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
        else if (kind === 'thinking') b.el = this.thinkBlock('', true);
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
        redraw(b, () => { renderMarkdown(b.el, b.text); this.tameLinks(b.el); scrollDown(); });
        break;
      }
      case 'text_end': { const b = get('text'); b.text = ev.content ?? b.text; renderMarkdown(b.el, b.text); this.tameLinks(b.el); break; }
      case 'thinking_start': get('thinking'); break;
      case 'thinking_delta': { const b = get('thinking'); b.text += ev.delta || ''; b.el.querySelector('.prose').textContent = b.text; break; }
      case 'thinking_end': {
        const b = get('thinking'); b.text = ev.content ?? b.text;
        b.el.querySelector('.prose').textContent = b.text;
        b.el.querySelector('.tool-name').textContent = 'Thought';
        break;
      }
      case 'toolcall_start': {
        const b = get('tool');
        nameTool(b.el, ev.toolName);
        if (ev.id) { b.id = ev.id; this.tools[ev.id] = b.el; }
        b.el.querySelector('.tool-state').textContent = 'writing…';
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
          b.el.querySelector('.tool-state').textContent = b.text.length < 100 ? 'writing…' : `writing… ${fmtK(b.text.length)} characters`;
        });
        break;
      }
      case 'toolcall_end': {
        const b = get('tool'); const tc = ev.toolCall || {};
        if (b.raf) { cancelAnimationFrame(b.raf); b.raf = 0; }
        nameTool(b.el, tc.name || b.el.dataset.name);
        b.el.querySelector('.tool-args').textContent = shortArgs(tc.arguments);
        b.el.querySelector('.tool-state').textContent = '';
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
    d.querySelector('.tool-state').textContent = 'running…';
    // What is being looked up, in the line that says the model is at work.
    const a = rec.args || {};
    if (rec.toolName === 'web_search' && a.query) waiting.say(`Searching: ${String(a.query).slice(0, 80)}`);
    if (rec.toolName === 'web_fetch' && a.url) waiting.say(`Reading: ${siteOf(a.url)}`);
    scrollDown();
  },
  onToolUpdate(rec) {
    const d = this.tools[rec.toolCallId];
    if (d && rec.partialResult) { d.querySelector('.tool-output').textContent = resultText(rec.partialResult); scrollDown(); }
  },
  onToolEnd(rec) {
    waiting.say(null);
    this.finishTool(rec.toolCallId, rec.toolName, rec.result, rec.isError, rec.args);
    scrollDown();
    if (this.project === CHAT) { cfiles.load(true); return; }
    if (activeTab === 'files' && panelShown()) loadFiles(state.filesPath);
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
    const d = stepBlock('summary', 'note', 'Summary of the earlier messages');
    d.querySelector('.tool-state').textContent = 'what the model now sees of them';
    d.querySelector('.body').append(el('pre', null, text || ''));
    return d;
  },
};

function sysLine(text, bad) {
  messagesEl.append(el('div', 'sys' + (bad ? ' bad' : ''), text));
  scrollDown();
}
function setBusy(b) {
  state.busy = b;
  $('stop-btn').hidden = !b;
  if (!b) waiting.stop();
  if (usage.open) renderUsagePanel();
  renderProjects();
}

// The line under the last message while the agent works. Until the model's first word it says
// what is being waited for: a model that is loading, or one that reads a long conversation
// without a graphics card, can be silent for minutes.
const waiting = {
  node: null,
  timer: null,
  answering: false,  // the model has written something in this run
  // sure: the page cannot tell that the model is still reading (it was opened during a run).
  start(sure = false) {
    if (this.node) return;
    const label = el('span'), seconds = el('span');
    seconds.setAttribute('aria-hidden', 'true');
    const mark = el('span', 'working');
    mark.setAttribute('aria-hidden', 'true');
    const node = el('div', 'status');
    node.setAttribute('role', 'status');
    node.append(mark, label, seconds);
    this.node = node;
    this.answering = false;
    this.doing = null;
    const began = Date.now();
    let loading = null;
    const show = () => {
      // One model for every conversation: while another one is at work, this one waits its turn.
      const others = state.chats.some((c) => c.working && c.file !== state.sessionFile)
        || state.working.some((name) => name !== state.current);
      const text = this.doing ? `${this.doing}…`
        : this.answering ? 'Working…'
        : loading ? `Loading the model ${loading}…`
          : others ? 'Waiting for the model: another conversation is using it too…'
            : sure ? 'Working…' : 'The model is reading the conversation…';
      if (label.textContent !== text) label.textContent = text;
    };
    this.show = show;
    const look = async () => {
      let m = null;
      try { m = (await api('/api/models')).find((x) => x.id === (state.boxModel || state.currentModel)); } catch (_) { /* asked again */ }
      if (this.node !== node || this.answering) return;
      const was = loading;
      loading = m && !m.loaded && m.status !== 'failed' ? m.id : null;
      if (was && !loading) loadModels();
      show();
    };
    let ticks = 0;
    this.timer = setInterval(() => {
      const s = Math.round((Date.now() - began) / 1000);
      seconds.textContent = s >= 3 ? `${s} s` : '';
      if (!this.answering && ++ticks % 2 === 0) look();
    }, 1000);
    show();
    look();
    this.place();
  },
  // What the model is looking up online right now ("Searching: ..."), or null when it is done.
  say(what) {
    this.doing = what;
    if (this.node) this.show();
  },
  // The model writes or a command runs: nothing is waited for any more.
  answers() {
    if (!this.node || this.answering) return;
    this.answering = true;
    this.show();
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

// What was sent while the agent works, above the composer until Pi hands it to the model (when
// the agent has finished). Each can be edited (it returns to the composer) or cancelled; the
// others keep waiting in their order. Pi's queue is two lists, by kind: the messages that go in
// at the agent's next step (steer) come before those that wait for its end (followUp).
function queueTexts(items, kind) {
  return (Array.isArray(items) ? items : [])
    .map((q) => (typeof q === 'string' ? q : messageText(q && (q.content ?? q.text))))
    .filter((t) => typeof t === 'string' && t)
    .map((text, pos) => ({ text, kind, pos }));
}
function setQueue(steering, followUp) {
  const list = $('queued');
  // The list is built anew each time, and through an empty one when a message is taken out:
  // remember where the keyboard was in it.
  if (list.contains(document.activeElement)) {
    state.queueFocus = { act: document.activeElement.dataset.act, row: [...list.children].indexOf(document.activeElement.closest('li')) };
  }
  state.queue = [...queueTexts(steering, 'steer'), ...queueTexts(followUp, 'followUp')];
  const many = state.queue.length > 1;
  const button = (act, name, label, title) => {
    const b = el('button', 'ghost queued-act');
    b.type = 'button';
    b.dataset.act = act;
    b.title = title;
    b.setAttribute('aria-label', label);
    b.append(icon(name, true));
    return b;
  };
  list.replaceChildren(...state.queue.map((q) => {
    const li = el('li', 'queued');
    const lbl = el('span', 'lbl');
    lbl.append(icon('clock', true), el('span', null, 'Waiting'));
    const txt = el('span', 'txt', q.text);
    txt.title = q.kind === 'steer' ? 'Sent at the agent\'s next step' : 'Sent when the agent has finished';
    const short = q.text.length > 60 ? q.text.slice(0, 60) + '…' : q.text;
    const edit = button('edit', 'pen', `Edit waiting message: ${short}`, 'Take this message back into the box below to change it');
    const drop = button('drop', 'x', `Cancel waiting message: ${short}`, 'Cancel this message');
    edit.addEventListener('click', () => chat.takeQueued({ kind: q.kind, pos: q.pos, text: q.text, edit: true }));
    drop.addEventListener('click', () => chat.takeQueued({ kind: q.kind, pos: q.pos, text: q.text, edit: false }));
    li.append(lbl, txt, edit, drop);
    return li;
  }));
  if (many) {
    const li = el('li', 'queued queued-all');
    const b = el('button', 'ghost queued-cancel', 'Cancel all');
    b.type = 'button';
    b.dataset.act = 'all';
    b.title = 'Take all waiting messages back into the box below';
    b.addEventListener('click', () => chat.takeQueued(null));
    li.append(b);
    list.append(li);
  }
  list.hidden = !state.queue.length;
  placeQueueFocus();
}
// Puts the keyboard back in the list after it was rebuilt: on the line that took the place of the
// one it was on, else on the last line, else in the composer. When one message is taken out, the
// list passes through an empty one and the others return one by one: `need` (known once the
// server has said how many return) is the number of lines to wait for, and a timer ends the wait.
let queueFocusTimer = 0;
function placeQueueFocus(now) {
  const f = state.queueFocus;
  if (!f) return;
  if (!now) {
    const taking = Object.keys(chat.taking).length > 0;
    const enough = state.queue.length > f.row || (f.need != null && !taking && state.queue.length >= f.need);
    if (!enough) {
      clearTimeout(queueFocusTimer);
      queueFocusTimer = setTimeout(() => placeQueueFocus(true), 1500);
      return;
    }
  }
  clearTimeout(queueFocusTimer);
  state.queueFocus = null;
  // Only when the rebuilding left the keyboard nowhere: not when the person went elsewhere.
  if (document.activeElement && document.activeElement !== document.body) return;
  const rows = [...$('queued').children];
  const row = rows[Math.min(f.row, rows.length - 1)];
  const b = row && (row.querySelector(`[data-act="${f.act}"]`) || row.querySelector('button'));
  if (b) b.focus(); else if (!$('input').disabled) $('input').focus();
}
// Text that comes back from the queue, in front of what is being written.
function toComposer(texts) {
  if (!texts.length) return;
  const t = $('input');
  t.value = [...texts, t.value].filter(Boolean).join('\n');
  fitInput();
  state.queueFocus = null;
  t.focus();
  t.setSelectionRange(t.value.length, t.value.length);
}

// Under the composer: the state of the link to the project's agent, when there is something to say.
function setConn(text, stopped = false) {
  $('conn').textContent = text;
  $('conn-start').hidden = !stopped;
}
$('conn-start').addEventListener('click', async () => {
  const name = state.current;
  if (!name) return;
  $('conn-start').disabled = true;
  try {
    await api(`/api/projects/${encodeURIComponent(name)}/start`, { method: 'POST' });
    chat.wake(name);
  } catch (e) { sysLine(e.message, true); }
  $('conn-start').disabled = false;
  loadProjects();
});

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
// The ring in the composer, and the panel it opens: what fills the model's context (the
// text it reads again at each step), and where Pi will summarise the older messages.
const usage = {
  stats: null,     // Pi's get_session_stats
  messages: null,  // the messages in the context, asked for when the panel is open
  system: {},      // conversation -> its instructions and tools in tokens, as last worked out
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
// answer written since the last summary read beyond the messages before it; the rest is shared
// between the messages in proportion to their size. After a summary Pi keeps some older messages:
// an answer among them still carries what it read before the summary, so only an answer newer
// than the summary counts, and until there is one the figure of before is kept.
function usageParts(total, messages, known) {
  const est = [];
  let summary = null;
  for (const m of messages) if (m.role === 'compactionSummary') summary = m;
  let system = null;
  for (const m of messages) {
    const fresh = !summary || (m.timestamp || 0) > (summary.timestamp || 0);
    if (m.role === 'assistant' && fresh && m.usage && (m.usage.input || m.usage.cacheRead)) {
      const before = est.reduce((a, [, n]) => a + n, 0);
      system = Math.max(0, m.usage.input + (m.usage.cacheRead || 0) + (m.usage.cacheWrite || 0) - before);
      break;
    }
    const p = messagePart(m);
    if (p) est.push(p);
  }
  if (system == null && known != null) system = known;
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
  // The ring's circle is 47.1 long (radius 7.5).
  $('usage-ring').setAttribute('stroke-dasharray', `${(0.471 * (pct || 0)).toFixed(1)} 47.1`);
  box.classList.toggle('high', pct != null && pct >= 80);
  $('usage-text').textContent = pct == null ? '?' : `${pct}%`;
  box.title = pct == null
    ? `What fills the model's context (${fmtK(c.contextWindow)} tokens)`
    : `What fills the model's context: ${fmtK(c.tokens || 0)} of ${fmtK(c.contextWindow)} tokens`;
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
  const conv = `${state.current}/${state.sessionFile}`;
  const parts = usageParts(total, usage.messages || [], usage.system[conv]);
  if (parts.system >= 1) usage.system[conv] = parts.system;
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
    // Not worked out yet (just after a summary, on a page opened since): said, not shown as 0.
    if (n == null) tr.append(name, el('td', 'num', '?'), el('td', 'num', ''));
    else tr.append(name, el('td', 'num', fmtInt(n)), el('td', 'num', pc(n)));
    rows.append(tr);
  };
  for (const [k, label, hint] of USAGE_PARTS) if (parts[k] >= 1 || k === 'system') row(k, label, k === 'system' && !(parts[k] >= 1) ? null : parts[k], hint);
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
document.addEventListener('click', (ev) => {
  if (usage.open && !ev.target.closest('#usage-panel, #usage')) closeUsagePanel();
});
$('up-compact-btn').addEventListener('click', () => {
  $('up-compact-btn').disabled = true;
  chat.send({ type: 'compact' });
});

// ---------- Composer ----------
function setComposer(on) {
  $('input').disabled = !on;
  $('send-btn').disabled = !on;
  $('think-select').disabled = !on;
  voice.draw();
  placeholder();
}
// What the empty box says: why nothing can be written, when it cannot.
function placeholder() {
  if (state.mode === 'chat') { $('input').placeholder = $('input').disabled ? 'The model is not connected' : 'Ask anything'; return; }
  $('input').placeholder = !$('input').disabled ? 'Message the agent'
    : !state.current ? 'Open a project to write to its agent'
      : 'The agent of this project is not connected';
}
// The box grows with what is typed, up to the height its style allows.
function fitInput() {
  const t = $('input');
  t.style.height = 'auto';
  t.style.height = t.scrollHeight + 'px';
}
$('input').addEventListener('input', fitInput);
voice.init();

$('composer').addEventListener('submit', (ev) => {
  ev.preventDefault();
  const typed = $('input').value;
  const attached = state.current === CHAT ? attach.ready() : [];
  if (!typed.trim() && !attached.length) return;
  if (state.current === CHAT && attach.busy) { attach.say('A file is still being sent to the box: wait a moment, then send.'); return; }
  // What was attached goes with the message as its last lines: the model is told where the files are.
  const text = attach.join(typed, attached);
  const cmd = { type: 'prompt', message: text };
  // The person's switches for this message; the server decides whether the model gets the tools.
  if (state.current === CHAT) { cmd.search = search.on(); cmd.files = files.on(); }
  if (state.busy) cmd.streamingBehavior = 'followUp';
  // As many conversations of the project work as may at a time: said here, the text stays.
  const others = state.chats.filter((c) => c.working && c.file !== state.sessionFile).length;
  const inChat = state.current === CHAT;
  if (!state.busy && others >= state.maxWorking) {
    const which = inChat ? (others === 1 ? 'One chat is' : `${others} chats are`)
      : others === 1 ? 'One conversation of this project is' : `${others} conversations of this project are`;
    sysLine(`${which} already working, the most at a time: this message was not sent. Wait until one has finished, or stop one, then send it again.`);
    return;
  }
  // A second conversation of the project starts to work: said once a project, where it happens.
  // Chats share no files, so there is nothing to say.
  const shared = !inChat && !state.busy && !chat.warned.has(state.current)
    && state.chats.some((c) => c.working && c.file !== state.sessionFile);
  const sentId = chat.send(cmd);
  if (sentId) {
    chat.prompts[sentId] = text;
    $('input').value = ''; fitInput();
    if (attached.length) attach.clear();
    if (shared) {
      chat.warned.add(state.current);
      sysLine('Another conversation of this project is at work too. Both work in the same folder and can change the same files; they take turns on the model, so each is slower.');
    }
  }
});
$('input').addEventListener('keydown', (ev) => {
  if (ev.key === 'Enter' && !ev.shiftKey && !ev.isComposing) { ev.preventDefault(); $('composer').requestSubmit(); }
});
$('stop-btn').addEventListener('click', () => chat.send({ type: 'abort' }));

// ---------- Side panel: files, preview, terminal ----------
// It opens when asked for (its button, a file to preview). On wide screens it is a column the
// person can resize, and the page remembers that it was open; on narrower ones it opens over the
// conversation, and fills a phone's screen.
let activeTab = 'files';
for (const t of document.querySelectorAll('.tab')) {
  t.addEventListener('click', () => showTab(t.dataset.tab));
}
function showTab(name) {
  if (name === 'terminal' && !can('terminal')) name = 'files';
  activeTab = name;
  for (const t of document.querySelectorAll('.tab')) t.setAttribute('aria-selected', String(t.dataset.tab === name));
  for (const b of document.querySelectorAll('.tab-body')) b.hidden = b.id !== 'tab-' + name;
  if (name === 'terminal' && state.current) { term.connect(state.current); setTimeout(() => term.fit(), 50); }
  if (name === 'files' && state.current) loadFiles(state.filesPath);
  if (name === 'history' && state.current) hist.load();
}

const wideScreen = window.matchMedia('(min-width: 1181px)');
const layoutEl = document.querySelector('.app');
const panelShown = () => document.body.dataset.panel === 'open';
function showPanel(show) {
  const inside = $('panel').contains(document.activeElement);
  document.body.dataset.panel = show ? 'open' : 'closed';
  $('panel-btn').setAttribute('aria-expanded', String(show));
  if (wideScreen.matches) prefs.set('llmbox-panel', show ? null : 'closed');
  if (show) showTab(activeTab);
  else if (inside) $('panel-btn').focus();
}
$('panel-btn').addEventListener('click', () => showPanel(!panelShown()));
$('panel-close').addEventListener('click', () => showPanel(false));

// The width is a share of the page, so it follows when the window changes size.
function setPanelShare(pct) {
  if (pct === null) { layoutEl.style.removeProperty('--panel-w'); return; }
  layoutEl.style.setProperty('--panel-w', pct.toFixed(1) + '%');
}
function clampPanelShare(px) {
  const total = layoutEl.clientWidth;
  const sidebar = $('sidebar').offsetWidth;
  const max = Math.min(0.7 * total, total - sidebar - 360);  // the conversation keeps 360 px
  return (100 * Math.max(320, Math.min(max, px))) / total;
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
  const list = $('file-list');
  let data;
  try { data = await api(`/api/projects/${encodeURIComponent(project)}/files?path=${encodeURIComponent(path)}`); }
  catch (e) { list.replaceChildren(el('li', 'note', 'Cannot list: ' + e.message)); return; }
  if (project !== state.current) return;
  state.filesPath = data.path ?? path;
  $('files-path').textContent = '/' + state.filesPath;
  $('files-up').disabled = !state.filesPath;
  list.replaceChildren();
  const entries = (data.entries || []).slice().sort((a, b) => (b.dir - a.dir) || a.name.localeCompare(b.name));
  if (!entries.length) list.append(el('li', 'note', 'Empty folder'));
  for (const e of entries) {
    const b = el('button');
    b.type = 'button';
    b.append(icon(e.dir ? 'folder' : 'file', true), el('span', 'n', e.name));
    if (!e.dir) b.append(el('span', 'm', humanSize(e.size)));
    b.addEventListener('click', () => {
      const p = joinPath(state.filesPath, e.name);
      if (e.dir) { closeFile(); loadFiles(p); }
      else if (/\.html?$/i.test(e.name)) openPreview(p);
      else showFile(p, e.size);
    });
    const li = el('li');
    li.append(b);
    list.append(li);
  }
}
function humanSize(n) {
  if (n == null) return '';
  if (n < 1024) return n + ' B';
  if (n < 1048576) return (n / 1024).toFixed(1) + ' KB';
  if (n < 1073741824) return (n / 1048576).toFixed(1) + ' MB';
  return (n / 1073741824).toFixed(1) + ' GB';
}
// A file's text, under the list.
async function showFile(path, size) {
  const view = $('file-text');
  $('file-name').textContent = path;
  $('file-view').hidden = false;
  view.textContent = '';
  if (size > 2 * 1048576) { view.textContent = `${humanSize(size)}: too large to show here.`; return; }
  const url = viewUrl(path);
  if (!url) { view.textContent = 'No view address for this project.'; return; }
  try {
    const res = await fetch(url, { credentials: 'omit' });
    if (!res.ok) throw new Error(res.status + ' ' + res.statusText);
    const buf = new Uint8Array(await res.arrayBuffer());
    const sample = buf.subarray(0, 4096);
    if (sample.includes(0)) { view.textContent = `Binary file (${humanSize(buf.length)}).`; return; }
    view.textContent = new TextDecoder().decode(buf);
  } catch (e) { view.textContent = 'Cannot read: ' + e.message; }
}
function closeFile() {
  $('file-view').hidden = true;
  $('file-text').textContent = '';
}
$('file-close').addEventListener('click', closeFile);
$('files-up').addEventListener('click', () => {
  const p = state.filesPath.split('/').slice(0, -1).join('/');
  closeFile();
  loadFiles(p);
});
$('files-refresh').addEventListener('click', () => loadFiles(state.filesPath));

// ---------- The files of a chat ----------
// A card of the conversation for one file of the chat: pressed, the file opens beside the chat.
function fileCard(path, word, size) {
  const b = el('button', 'file-card');
  b.type = 'button';
  const name = path.split('/').pop();
  b.append(icon(/\.(png|jpe?g|gif|webp|svg)$/i.test(name) ? 'eye' : 'file', true));
  if (word) b.append(el('span', 'w', word));
  b.append(el('span', 'n', word ? path : name));
  if (size) b.append(el('span', 'm', size));
  b.title = `Open ${path}`;
  b.addEventListener('click', () => cfiles.openFile(path));
  return b;
}

// The panel beside a chat: the list of the chat's folder, one file shown, the downloads.
const cfiles = {
  file: null,      // the chat (its conversation file) the panel is for
  data: null,      // the server's last list
  shown: null,     // the path of the file that is open
  closedFor: null, // the chat whose panel the person closed: it stays closed until asked for
  chat(file) {
    if (file === this.file) return;
    this.file = file || null;
    this.data = null;
    this.back();
    attach.clear();
    this.draw();
    this.show(false);
    if (this.file) this.load(true);
  },
  leave() {
    this.file = null;
    this.data = null;
    this.back();
    attach.clear();
    this.draw();
    document.body.dataset.panel = 'closed';
  },
  // opening: the panel may open by itself (wide screens), when the chat has files.
  async load(opening) {
    const file = this.file;
    if (!file || state.current !== CHAT) return;
    let data;
    try { data = await api(`/api/chat/files/${encodeURIComponent(file)}`); } catch (_) { return; }
    if (file !== this.file) return;
    const had = !!(this.data && this.data.files.length);
    this.data = data;
    this.draw();
    if (opening && !had && data.files.length && wideScreen.matches && this.closedFor !== file && prefs.get('llmbox-chat-files') !== 'closed') this.show(true);
    if (this.shown && panelShown()) {
      if (data.files.some((f) => f.path === this.shown)) this.view(this.shown); else this.back();
    }
  },
  show(open) {
    const inside = $('chat-panel').contains(document.activeElement);
    document.body.dataset.panel = open ? 'open' : 'closed';
    $('cf-btn').setAttribute('aria-expanded', String(open));
    if (!open && inside) $('cf-btn').focus();
  },
  url(path, download) {
    if (!this.data) return null;
    return this.data.view + path.split('/').map(encodeURIComponent).join('/') + (download ? '?download=1' : '');
  },
  draw() {
    const list = (this.data && this.data.files) || [];
    $('cf-btn').hidden = !list.length;
    $('cf-count').textContent = list.length ? String(list.length) : '';
    $('cf-all').hidden = !list.length;
    if (this.file) $('cf-all').href = `/api/chat/files/${encodeURIComponent(this.file)}/archive`;
    const ul = $('cf-list');
    ul.replaceChildren();
    if (!list.length) ul.append(el('li', 'note', 'This chat has no files yet. What you attach and what the model writes shows here.'));
    for (const f of list.slice().sort((a, b) => a.path.localeCompare(b.path))) {
      const li = el('li', 'cf-row');
      const b = el('button');
      b.type = 'button';
      b.append(icon(f.special ? 'note' : 'file', true), el('span', 'n', f.path), el('span', 'm', f.special ? 'not a plain file' : humanSize(f.size)));
      b.disabled = !!f.special;
      b.addEventListener('click', () => this.openFile(f.path));
      li.append(b);
      if (!f.special) {
        const a = el('a', 'ghost');
        a.href = this.url(f.path, true);
        a.setAttribute('download', f.path.split('/').pop());
        a.setAttribute('aria-label', `Download ${f.path}`);
        a.title = 'Download';
        a.append(icon('dl', true));
        li.append(a);
      }
      ul.append(li);
    }
    const d = this.data;
    $('cf-size').textContent = !d ? ''
      : `This chat: ${humanSize(d.bytes)} of ${humanSize(d.chat_max_bytes)}. All chats: ${humanSize(d.total_bytes)} of ${humanSize(d.total_max_bytes)}.`
        + (d.truncated ? ' The list is cut: the folder holds more files than are shown.' : '')
        + ' Chats and their files are in no backup.';
  },
  // A card or a row was pressed: the panel opens on that file.
  async openFile(path) {
    if (!this.data || !this.data.files.some((f) => f.path === path)) await this.load(false);
    this.closedFor = null;
    this.show(true);
    if (this.data && this.data.files.some((f) => f.path === path)) this.view(path);
    else { this.back(); sysLine(`${path} is no longer in the folder of this chat.`); }
  },
  back() {
    this.shown = null;
    $('cf-view').hidden = true;
    $('cf-list').hidden = false;
    $('cf-size').hidden = false;
    $('cf-ask').hidden = true;
    $('cf-frame').removeAttribute('src');
    $('cf-img').removeAttribute('src');
    $('cf-text').textContent = '';
  },
  async view(path) {
    const f = this.data.files.find((x) => x.path === path);
    const url = this.url(path);
    this.shown = path;
    $('cf-view').hidden = false;
    $('cf-list').hidden = true;
    $('cf-size').hidden = true;
    $('cf-ask').hidden = true;
    $('cf-name').textContent = `${path} (${humanSize(f.size)})`;
    $('cf-dl').href = this.url(path, true);
    $('cf-dl').setAttribute('download', path.split('/').pop());
    const parts = { text: $('cf-text'), img: $('cf-img-box'), frame: $('cf-frame'), other: $('cf-other') };
    const only = (which) => { for (const k of Object.keys(parts)) parts[k].hidden = k !== which; };
    const other = (why) => { $('cf-other').textContent = why; only('other'); };
    const fresh = url + '?_=' + f.modified + '-' + f.size;
    if (/\.(png|jpe?g|gif|webp|bmp|ico|svg)$/i.test(path)) {
      $('cf-img').alt = path;
      $('cf-img').src = fresh;
      only('img');
    } else if (/\.html?$/i.test(path)) {
      // Shown apart from this page: it cannot use the page's cookie or the box's API.
      $('cf-frame').src = fresh;
      only('frame');
    } else if (/\.pdf$/i.test(path)) {
      other(`A PDF (${humanSize(f.size)}) cannot be shown here. Download it to open it.`);
    } else if (f.size > 2 * 1048576) {
      other(`${humanSize(f.size)}: too large to show here. Download it to open it.`);
    } else {
      $('cf-text').textContent = '';
      only('text');
      try {
        const res = await fetch(fresh, { credentials: 'omit' });
        if (!res.ok) throw new Error(res.status + ' ' + res.statusText);
        const buf = new Uint8Array(await res.arrayBuffer());
        if (this.shown !== path) return;
        if (buf.subarray(0, 4096).includes(0)) other(`Not a text file (${humanSize(buf.length)}): it cannot be shown here. Download it to open it.`);
        else $('cf-text').textContent = new TextDecoder().decode(buf);
      } catch (e) { other('Cannot read: ' + e.message); }
    }
  },
  async remove() {
    const path = this.shown;
    if (!path || !this.file) return;
    try { await api(`/api/chat/files/${encodeURIComponent(this.file)}/file?path=${encodeURIComponent(path)}`, { method: 'DELETE' }); }
    catch (e) { sysLine(`${path} was not deleted: ${e.message}`, true); }
    attach.drop(path);
    this.back();
    this.load(false);
  },
};
$('cf-btn').addEventListener('click', () => {
  const open = !panelShown();
  cfiles.closedFor = open ? null : cfiles.file;
  if (wideScreen.matches) prefs.set('llmbox-chat-files', open ? null : 'closed');
  cfiles.show(open);
});
$('cf-close').addEventListener('click', () => {
  cfiles.closedFor = cfiles.file;
  if (wideScreen.matches) prefs.set('llmbox-chat-files', 'closed');
  cfiles.show(false);
});
$('cf-refresh').addEventListener('click', () => cfiles.load(false));
$('cf-back').addEventListener('click', () => cfiles.back());
$('cf-del').addEventListener('click', () => { $('cf-ask').hidden = !$('cf-ask').hidden; });
$('cf-del-no').addEventListener('click', () => { $('cf-ask').hidden = true; });
$('cf-del-yes').addEventListener('click', () => cfiles.remove());

// What the person attaches to the next message: each file is sent to the box at once, kept in
// `uploads/` of the chat's folder, and named in the message, so that the model knows where it is.
const ATTACHED = 'Attached files, in the folder of this chat:';
const attach = {
  items: [],   // { name, size, path (once it is on the box), failed }
  busy: 0,     // files on their way
  say(text) {
    $('attach-note').textContent = text || '';
    $('attach-note').hidden = !text;
  },
  ready() { return this.items.filter((i) => i.path); },
  clear() { this.items = []; this.say(''); this.draw(); },
  drop(path) { this.items = this.items.filter((i) => i.path !== path); this.draw(); },
  // The message as it is sent, and back: the text and the files named under it.
  join(text, items) {
    if (!items.length) return text;
    return `${text.trim()}\n\n${ATTACHED}\n${items.map((i) => `- ${i.path} (${humanSize(i.size)})`).join('\n')}`.trim();
  },
  split(text) {
    const at = text.lastIndexOf(ATTACHED);
    if (at < 0 || (at > 0 && text[at - 1] !== '\n')) return [text, []];
    const found = [];
    for (const line of text.slice(at + ATTACHED.length).split('\n')) {
      const m = /^- (.+) \(([^()]+)\)$/.exec(line);
      if (m) found.push({ path: m[1], size: m[2] });
      else if (line.trim()) return [text, []];
    }
    return found.length ? [text.slice(0, at).trim(), found] : [text, []];
  },
  draw() {
    const ul = $('attached');
    ul.hidden = !this.items.length;
    ul.replaceChildren();
    for (const it of this.items) {
      const li = el('li', it.path ? null : 'sending');
      li.append(icon('file', true), el('span', 'n', it.name), el('span', 'm', it.path ? humanSize(it.size) : 'sending…'));
      const x = el('button', 'ghost');
      x.type = 'button';
      x.setAttribute('aria-label', `Remove ${it.name}`);
      x.title = 'Remove';
      x.append(icon('x', true));
      x.disabled = !it.path;
      x.addEventListener('click', () => this.remove(it));
      li.append(x);
      ul.append(li);
    }
  },
  async remove(it) {
    this.items = this.items.filter((i) => i !== it);
    this.draw();
    try { await api(`/api/chat/files/${encodeURIComponent(cfiles.file)}/file?path=${encodeURIComponent(it.path)}`, { method: 'DELETE' }); } catch (_) { /* gone already */ }
    cfiles.load(false);
  },
  async add(list) {
    const chosen = [...list];
    if (!chosen.length || state.current !== CHAT) return;
    this.say('');
    // Another chat was asked for and has not opened yet: the files are for that one.
    for (let i = 0; chat.moving && i < 1200; i++) await new Promise((ok) => setTimeout(ok, 50));
    if (state.current !== CHAT) return;
    if (chat.moving) { this.say('The chat is not open yet: try again in a moment.'); return; }
    if (!files.info || !files.info.permitted) { this.say('This box does not let its chats use files.'); return; }
    if (files.info.model_refusal) { this.say(`No files here: ${files.info.model_refusal}.`); return; }
    const file = cfiles.file;
    if (!file || !chat.ws) { this.say('The chat is not connected yet: try again in a moment.'); return; }
    // The model has to get its file tools to read what is attached.
    if (!files.wanted()) { prefs.set('llmbox-files', 'on'); files.draw(); }
    const said = [];
    for (const f of chosen) {
      if (f.size > files.info.file_max_bytes) {
        said.push(`"${f.name}" is ${humanSize(f.size)}: larger than ${humanSize(files.info.file_max_bytes)}, the most one attached file may be.`);
        continue;
      }
      const it = { name: f.name, size: f.size, path: null };
      this.items.push(it);
      this.busy++;
      this.draw();
      try {
        const kept = await api(`/api/chat/files/${encodeURIComponent(file)}/upload?name=${encodeURIComponent(f.name)}`, { method: 'POST', body: f, headers: { 'Content-Type': 'application/octet-stream' } });
        it.path = kept.path; it.name = kept.name; it.size = kept.size;
      } catch (e) {
        this.items = this.items.filter((i) => i !== it);
        said.push(/^\d{3} /.test(e.message) || e.message === 'Failed to fetch' ? `"${f.name}" was not attached: the box did not take it (${e.message}).` : e.message);
      }
      this.busy--;
      if (file !== cfiles.file) return;
      this.draw();
    }
    this.say(said.join(' '));
    cfiles.load(true);
    $('input').focus();
  },
};
$('attach-btn').addEventListener('click', () => $('attach-input').click());
$('attach-input').addEventListener('change', () => { attach.add($('attach-input').files); $('attach-input').value = ''; });
$('input').addEventListener('paste', (ev) => {
  const got = ev.clipboardData && ev.clipboardData.files;
  if (state.current !== CHAT || !got || !got.length) return;
  ev.preventDefault();
  attach.add(got);
});
// Files dropped on the conversation of a chat are attached; anywhere else the page stays as it is.
const dropZone = document.querySelector('.main');
const carriesFiles = (ev) => state.current === CHAT && ev.dataTransfer && [...ev.dataTransfer.types].includes('Files');
dropZone.addEventListener('dragover', (ev) => {
  if (!carriesFiles(ev)) return;
  ev.preventDefault();
  dropZone.classList.add('dropping');
});
dropZone.addEventListener('dragleave', (ev) => { if (!dropZone.contains(ev.relatedTarget)) dropZone.classList.remove('dropping'); });
dropZone.addEventListener('drop', (ev) => {
  dropZone.classList.remove('dropping');
  if (!carriesFiles(ev)) return;
  ev.preventDefault();
  attach.add(ev.dataTransfer.files);
});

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
      theme: this.colours(),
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
  // Dark in both looks, in the colours of the page.
  colours() {
    const css = getComputedStyle(document.documentElement);
    return { background: css.getPropertyValue('--term-bg').trim(), foreground: css.getPropertyValue('--term-text').trim() };
  },
  recolour() { if (this.xt) this.xt.options.theme = this.colours(); },
  sendBytes(b) { if (this.ws && this.ws.readyState === WebSocket.OPEN) this.ws.send(b); },
  sendResize(cols, rows) {
    if (this.ws && this.ws.readyState === WebSocket.OPEN) this.ws.send(JSON.stringify({ type: 'resize', cols, rows }));
  },
  fit() {
    if (!this.xt || activeTab !== 'terminal' || !panelShown()) return;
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
      // Closed by the server when the box stops allowing the terminal: ask before saying why.
      loadPermissions().then(() => this.xt.write('\r\n\x1b[2m[terminal closed: ' + (can('terminal')
        ? 'press the Terminal tab to open it again' : 'this box does not let the page use the terminal') + ']\x1b[0m\r\n'));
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

// ---------- Live use: what the project, the box and the graphics card use now ----------
// At the foot of the side panel. Asked for every few seconds, and only while someone can see
// it: the panel open and the page in front.
const live = {
  timer: null,
  asking: false,
  twice: false,   // the processor's use needs two readings: the second one is asked for soon
  shape: '',      // the groups and rows drawn, to change only their numbers while it stays the same
  seen() { return panelShown() && state.mode !== 'chat' && document.visibilityState === 'visible'; },
  // Now, and from then on: when the panel opens, the page comes to the front, the project changes.
  restart() {
    clearTimeout(this.timer);
    this.timer = null;
    this.ask();
  },
  async ask() {
    if (this.asking || !this.seen()) return;
    this.asking = true;
    // The chat space has no numbers of its own to show: its side panel is never open.
    const project = state.current === CHAT ? null : state.current;
    let wait = 4000;
    try {
      const res = await fetch(project ? `/api/projects/${encodeURIComponent(project)}/use` : '/api/use', { credentials: 'same-origin' });
      if (!res.ok) throw new Error(String(res.status));
      const use = await res.json();
      if (project !== (state.current === CHAT ? null : state.current)) wait = 0;
      else {
        this.draw(this.groups(use));
        const c = use.container;
        const again = !!c && c.measured && c.cpu_cores === null && !this.twice;
        this.twice = again;
        if (again) wait = 1200;
      }
    } catch (_) {
      // The server is away or the project is gone: nothing to show, and no hurry to ask again.
      this.draw([]);
      wait = 15000;
    }
    this.asking = false;
    clearTimeout(this.timer);
    this.timer = this.seen() ? setTimeout(() => this.ask(), wait) : null;
  },
  // 0.4 / 4 GB, 48 MB / 4 GB, or the amount alone when there is nothing it is "of".
  amount(used, total) {
    const say = (mb) => (mb < 100 ? [String(Math.round(mb)), 'MB'] : [(mb / 1024).toFixed(1).replace(/\.0$/, ''), 'GB']);
    const [u, uu] = say(used);
    if (total === null) return `${u} ${uu}`;
    const [t, tu] = say(total);
    return uu === tu ? `${u} / ${t} ${tu}` : `${u} ${uu} / ${t} ${tu}`;
  },
  memory(used, total) {
    if (used === null) return null;
    const share = total ? Math.min(1, used / total) : null;
    return { k: 'Memory', v: this.amount(used, total || null), share, high: share !== null && share >= 0.9 };
  },
  // What to draw: [{ name, note }] or [{ name, rows: [{ k, v, share, high, title }] }].
  groups(use) {
    const out = [];
    const c = use.container;
    const box = use.box || {};
    if (c && state.current) {
      const g = { name: 'This project', rows: [] };
      if (!c.running) g.note = 'Stopped';
      else if (!c.measured) g.note = 'Running; its use cannot be measured on this machine';
      else {
        // "of 4 GB" only where the kernel holds that limit for the container.
        const m = this.memory(c.memory_mb, c.memory_limit_mb);
        if (m) g.rows.push(m);
        const of = c.cpu_limit_cores || box.cpus || null;
        if (c.cpu_cores === null || !of) g.rows.push({ k: 'Processor', v: '…', share: 0 });
        else {
          const share = Math.min(1, c.cpu_cores / of);
          g.rows.push({
            k: 'Processor', v: Math.round(share * 100) + '%', share,
            title: `${c.cpu_cores} of the ${of} processor cores ${c.cpu_limit_cores ? 'this project may use' : 'of the box'}`,
          });
        }
      }
      out.push(g);
    }
    const m = this.memory(box.memory_used_mb ?? null, box.memory_total_mb ?? null);
    if (m) out.push({ name: 'The box', rows: [m] });
    const cards = use.cards || [];
    cards.forEach((card, i) => {
      const g = { name: cards.length > 1 ? `Graphics card ${i + 1}` : 'Graphics card', rows: [] };
      const cm = this.memory(card.memory_used_mb, card.memory_total_mb);
      if (cm) g.rows.push(cm);
      if (card.load_percent !== null) g.rows.push({ k: 'Load', v: card.load_percent + '%', share: card.load_percent / 100 });
      if (g.rows.length) out.push(g);
    });
    return out;
  },
  draw(groups) {
    const el = $('live');
    el.hidden = !groups.length;
    const shape = JSON.stringify(groups.map((g) => [g.name, g.note || '', (g.rows || []).map((r) => r.k)]));
    if (shape !== this.shape) {
      this.shape = shape;
      for (const old of el.querySelectorAll('.g')) old.remove();
      for (const g of groups) {
        const box = document.createElement('div');
        box.className = g === groups[0] && groups.length > 2 ? 'g first' : 'g';
        box.setAttribute('role', 'group');
        box.setAttribute('aria-label', g.name);
        const name = document.createElement('div');
        name.className = 'grp';
        name.textContent = g.name;
        box.append(name);
        if (g.note) {
          const note = document.createElement('p');
          note.className = 'note';
          note.textContent = g.note;
          box.append(note);
        }
        for (const r of g.rows || []) {
          const row = document.createElement('div');
          row.className = 'm';
          for (const cls of ['k', 'b', 'v']) {
            const part = document.createElement('span');
            part.className = cls;
            row.append(part);
          }
          row.children[0].textContent = r.k;
          row.children[1].setAttribute('aria-hidden', 'true');
          row.children[1].append(document.createElement('span'));
          box.append(row);
        }
        el.append(box);
      }
    }
    const rows = el.querySelectorAll('.m');
    groups.flatMap((g) => g.rows || []).forEach((r, i) => {
      const row = rows[i];
      row.classList.toggle('high', !!r.high);
      row.title = r.title || '';
      row.children[1].classList.toggle('none', r.share === null);
      row.children[1].firstChild.style.width = (r.share === null ? 0 : Math.max(0, r.share) * 100).toFixed(1) + '%';
      row.children[2].textContent = r.v;
    });
  },
};
new MutationObserver(() => live.restart()).observe(document.body, { attributes: true, attributeFilter: ['data-panel'] });
document.addEventListener('visibilitychange', () => live.restart());
window.addEventListener('hashchange', () => { live.twice = false; live.draw([]); live.restart(); });

// ---------- Start ----------
// A person back on a page whose agent was stopped for lack of use: it starts again.
const wakeAsleep = () => { if (chat.asleep && chat.project && !document.hidden) chat.wake(chat.project); };
for (const ev of ['focus', 'pointerdown', 'keydown']) window.addEventListener(ev, wakeAsleep);
document.addEventListener('visibilitychange', wakeAsleep);

// Chat is shown as Chat from the first moment, not once the server has answered.
if (location.hash.slice(1).split('/')[0] === CHAT || (location.hash.length < 2 && prefs.get('llmbox-mode') === 'chat')) document.body.dataset.mode = 'chat';
else if (location.hash === '#_mail' || (location.hash.length < 2 && prefs.get('llmbox-mode') === 'mail')) document.body.dataset.mode = 'mail';

(async function start() {
  hist.init();
  mailbox.init();
  done.init();
  theme.show();
  setComposer(false);
  await loadPermissions();
  await Promise.all([people.load(), loadProjects(), loadModels(), options.loadLimits()]);
  // #project, or #project/conversation (its file) as the page writes it once one is open.
  // #_chat or #_chat/conversation is a chat (no project has that name). Without an address,
  // the mode this browser was in last.
  let wanted = '';
  const [hashProject, hashFile] = location.hash.slice(1).split('/');
  try { wanted = decodeURIComponent(hashProject); } catch (_) { /* not a project's name */ }
  if (wanted === CHAT) enterChat(hashFile ? { file: hashFile } : null);
  else if (wanted && projectOf(wanted)) selectProject(wanted, hashFile ? { file: hashFile } : null);
  else if (can('mail') && (wanted === '_mail' || (!wanted && prefs.get('llmbox-mode') === 'mail'))) mailbox.enter();
  else if (prefs.get('llmbox-mode') === 'chat') enterChat(null);
  else document.body.dataset.mode = 'code';
  setInterval(() => { loadProjects(); loadPermissions(); }, 15000);
  // From now on the drawer slides; before, it would slide away while the page loads.
  document.body.classList.add('ready');
})();
