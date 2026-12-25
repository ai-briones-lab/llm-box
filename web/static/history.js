// SPDX-License-Identifier: GPL-3.0-or-later
// The history of a project: the state of its files after each answer that changed them (the
// server keeps them as commits, out of the project's reach), what each one changed, and the
// way back. Loaded before app.js, which calls it; it uses app.js's helpers when it is called.
'use strict';

const hist = {
  project: null,   // the project the list was drawn for
  data: null,      // the server's last answer for it
  open: null,      // the id of the entry that is shown
  // What the server adds to the person's message for the model after a step back (history.rs).
  NOTE: '(Note added by the page: since your last answer here, the person put the files of this project back to an earlier state. They may differ from what you remember: read a file again before you change it.)',

  url(rest) { return `/api/projects/${encodeURIComponent(this.project || state.current)}/history${rest || ''}`; },

  init() {
    $('history-refresh').addEventListener('click', () => this.load());
    $('history-close').addEventListener('click', () => this.close());
    $('opt-hist-clear').addEventListener('click', () => this.askClear($('opt-hist-confirm').hidden));
    $('opt-hist-no').addEventListener('click', () => { this.askClear(false); $('opt-hist-clear').focus(); });
    $('opt-hist-go').addEventListener('click', () => this.clear());
  },

  // A person's message as they wrote it, and what to say when the server added its note.
  ownWords(text) {
    const end = '\n\n' + this.NOTE;
    if (!text || !text.endsWith(end)) return { text };
    return { text: text.slice(0, -end.length), told: 'With this message the model was told that the files went back to an earlier state.' };
  },

  when(secs) {
    const d = new Date(secs * 1000);
    if (!secs || Number.isNaN(d.getTime())) return '';
    const time = d.toLocaleTimeString([], { hour: '2-digit', minute: '2-digit' });
    if (new Date().toDateString() === d.toDateString()) return 'today ' + time;
    return d.toLocaleDateString([], { day: 'numeric', month: 'short', year: d.getFullYear() === new Date().getFullYear() ? undefined : 'numeric' }) + ' ' + time;
  },
  size(bytes) {
    if (bytes >= 1e9) return (bytes / 1e9).toFixed(1) + ' GB';
    if (bytes >= 1e6) return (bytes / 1e6).toFixed(1) + ' MB';
    return Math.max(1, Math.round(bytes / 1e3)) + ' KB';
  },
  files(n) { return n === 1 ? '1 file' : `${n || 0} files`; },
  lines(c) {
    const s = el('span', 'hist-n');
    if (c.added) s.append(el('span', 'add', '+' + c.added));
    if (c.removed) s.append(el('span', 'del', '\u2212' + c.removed));
    return s;
  },

  // ----- The list -----
  async load(more) {
    const project = state.current;
    if (!project || project === CHAT) return;
    if (this.project !== project) { this.project = project; this.data = null; this.close(); $('history-list').replaceChildren(); }
    let data;
    try { data = await api(this.url(more ? `?skip=${this.data.commits.length}` : '')); }
    catch (e) { if (project === state.current) this.say('The history could not be read: ' + e.message); return; }
    if (project !== state.current) return;
    if (more && this.data && data.available) data.commits = this.data.commits.concat(data.commits);
    this.data = data;
    this.draw();
  },
  say(text) {
    $('history-note').textContent = text;
    $('history-note').hidden = !text;
  },
  draw() {
    const d = this.data, list = $('history-list');
    list.replaceChildren();
    $('history-skipped').hidden = true;
    if (!d.available) { $('history-state').textContent = ''; this.say(d.reason); return; }
    $('history-state').textContent = d.total ? `${d.total === 1 ? '1 state' : d.total + ' states'} kept \u00b7 ${this.size(d.bytes)} on disk` : '';
    this.say(d.total ? '' : 'No history yet. After each answer that changes files, the state of the project is kept here, and you can go back to it.');
    if (d.skipped && d.skipped.length) {
      const names = d.skipped.slice(0, 4).map((f) => `${f.path} (${this.size(f.size)})`).join(', ');
      $('history-skipped').textContent = `Not in the history, larger than ${d.max_file_mb} MB: ${names}${d.skipped.length > 4 ? ` and ${d.skipped.length - 4} more` : ''}. Going back does not change them.`;
      $('history-skipped').hidden = false;
    }
    d.commits.forEach((c, i) => {
      const b = el('button');
      b.type = 'button';
      b.dataset.id = c.id;
      if (c.id === this.open) b.setAttribute('aria-current', 'true');
      const top = el('span', 'hist-top');
      top.append(el('span', 'n', c.title));
      if (i === 0) top.append(el('span', 'hist-now', 'now'));
      const sub = el('span', 'hist-sub', `${this.when(c.time)} \u00b7 ${this.files(c.files)} `);
      sub.append(this.lines(c));
      b.append(top, sub);
      b.addEventListener('click', () => this.show(c.id));
      const li = el('li');
      li.append(b);
      list.append(li);
    });
    if (d.more) {
      const b = el('button', 'hist-more', 'Show earlier states');
      b.type = 'button';
      b.addEventListener('click', () => this.load(true));
      const li = el('li');
      li.append(b);
      list.append(li);
    }
  },

  // ----- One entry: what it changed, and the way back to it -----
  close() {
    this.open = null;
    $('history-view').hidden = true;
    $('history-body').replaceChildren();
    for (const b of document.querySelectorAll('#history-list [aria-current]')) b.removeAttribute('aria-current');
  },
  async show(id) {
    const project = this.project;
    this.open = id;
    for (const b of document.querySelectorAll('#history-list button[data-id]')) {
      if (b.dataset.id === id) b.setAttribute('aria-current', 'true'); else b.removeAttribute('aria-current');
    }
    const body = $('history-body');
    $('history-title').textContent = '';
    body.replaceChildren(el('p', 'hint', 'Reading\u2026'));
    $('history-view').hidden = false;
    let c;
    try { c = await api(this.url('/' + id)); }
    catch (e) { if (this.open === id) body.replaceChildren(el('p', 'hint', 'This entry could not be read: ' + e.message)); return; }
    if (this.open !== id || project !== state.current) return;
    $('history-title').textContent = c.title;
    body.replaceChildren();
    const meta = [this.when(c.time)];
    if (c.kind === 'answer') meta.push(c.model ? `an answer of ${c.model}` : 'an answer');
    body.append(el('p', 'hint', meta.join(' \u00b7 ')));
    body.append(this.backBox(c));
    if (c.cut) body.append(el('p', 'hint', 'There is more than is shown here: only the beginning of the changes.'));
    const parts = this.split(c.diff || '');
    c.files.forEach((f, i) => body.append(this.fileBlock(f, parts[i], c.files.length <= 3)));
    if (!c.files.length) body.append(el('p', 'hint', 'No file changed.'));
    body.scrollTop = 0;
  },
  // Git's changes of one commit, file by file: each starts with a line `diff --git`, and no
  // line of a file's content can start so (those start with a space, + or -).
  split(diff) {
    const parts = [];
    for (const line of diff.split('\n')) {
      if (line.startsWith('diff --git ')) parts.push([]);
      else if (parts.length) parts[parts.length - 1].push(line);
    }
    return parts;
  },
  fileBlock(f, lines, unfolded) {
    const d = el('details', 'hist-file');
    d.open = !!unfolded;
    const s = el('summary');
    s.append(el('span', 'n', f.path));
    if (f.change !== 'changed') s.append(el('span', 'hist-kind ' + f.change, f.change === 'added' ? 'new' : 'deleted'));
    s.append(this.lines(f));
    const pre = el('pre');
    const from = lines ? lines.findIndex((l) => l.startsWith('@@')) : -1;
    if (f.binary) pre.textContent = 'Not text, or too large to compare line by line.';
    else if (from < 0) pre.textContent = lines ? 'Nothing to show: only the kind of file or its permissions changed.' : 'Not shown here: the changes of this entry are too long.';
    else {
      for (const l of lines.slice(from)) {
        if (l === '') continue;
        // "@@ -3,7 +3,8 @@" is where a piece starts in the file as it is after the change.
        const at = l[0] === '@' && l.match(/^@@ -\d+(?:,\d+)? \+(\d+)/);
        if (at) pre.append(el('span', 'hunk', at[1] === '0' ? 'The file is empty now' : 'From line ' + at[1]), '\n');
        else if (l[0] === '\\') pre.append(el('span', 'hunk', '(no line end at the end of the file)'), '\n');
        else pre.append(el('span', l[0] === '+' ? 'add' : l[0] === '-' ? 'del' : null, l), '\n');
      }
    }
    d.append(s, pre);
    return d;
  },
  // "Go back to here", with what it does said before it is done.
  backBox(c) {
    const box = el('div', 'hist-back');
    const commits = (this.data && this.data.commits) || [];
    const at = commits.findIndex((x) => x.id === c.id);
    if (at === 0) { box.append(el('p', 'hint', 'The files are in this state now.')); return box; }
    if (!can('rewind')) return box;
    const go = el('button', 'btn', 'Go back to here\u2026');
    go.type = 'button';
    const ask = el('div', 'hist-ask');
    ask.hidden = true;
    const later = at > 0 ? at : null;
    ask.append(el('p', null, `The files of the project become what they were right after this entry${later ? `: what the ${later === 1 ? 'entry' : later + ' entries'} above it changed is taken back` : ''}. Nothing is lost: the files as they are now stay in the history, and you can go back to them the same way.`));
    ask.append(el('p', null, 'The conversations stay as they are. With your next message, the model is told that the files went back.'));
    const yes = el('button', 'btn primary', 'Go back');
    const no = el('button', 'btn', 'Keep the files as they are');
    yes.type = no.type = 'button';
    const err = el('p', 'error');
    err.setAttribute('role', 'alert');
    err.hidden = true;
    const row = el('div', 'row');
    row.append(yes, no);
    ask.append(row, err);
    go.setAttribute('aria-expanded', 'false');
    go.addEventListener('click', () => { ask.hidden = !ask.hidden; go.setAttribute('aria-expanded', String(!ask.hidden)); if (!ask.hidden) no.focus(); });
    no.addEventListener('click', () => { ask.hidden = true; go.setAttribute('aria-expanded', 'false'); go.focus(); });
    yes.addEventListener('click', async () => {
      yes.disabled = no.disabled = true;
      err.hidden = true;
      try {
        const done = await api(this.url('/rewind'), { json: { to: c.id } });
        this.close();
        if (done.same) this.say('The files were in that state already.');
        await this.load();
      } catch (e) {
        err.textContent = e.message;
        err.hidden = false;
        yes.disabled = no.disabled = false;
      }
    });
    box.append(go, ask);
    return box;
  },

  // ----- What the server says while the page is open -----
  onRecord(rec) {
    if (rec.error) { sysLine(rec.error, true); return; }
    if (activeTab === 'history' && panelShown()) this.load();
    if (rec.kind === 'cleared') return;
    if (rec.kind === 'rewind') {
      sysLine('The files of this project went back to an earlier state. With your next message, the model is told.');
      if (activeTab === 'files' && panelShown()) { closeFile(); loadFiles(state.filesPath); }
      return;
    }
    // Under the answer that made the commit, in the conversation it belongs to.
    if (rec.kind !== 'answer' || !rec.commit) return;
    if (rec.conversation && state.sessionFile && rec.conversation !== state.sessionFile) return;
    messagesEl.append(this.answerLine(rec));
    scrollDown();
  },
  answerLine(rec) {
    const line = el('div', 'sys hist-line');
    line.append(el('span', null, `${this.files(rec.files)} changed, kept in the history.`));
    const look = el('button', 'link', 'Show');
    look.type = 'button';
    look.addEventListener('click', async () => {
      activeTab = 'history';
      showPanel(true);
      await this.load();
      this.show(rec.commit);
    });
    line.append(look);
    if (!can('rewind')) return line;
    const undo = el('button', 'link', 'Undo these changes');
    undo.type = 'button';
    const ask = el('span', 'hist-undo');
    ask.hidden = true;
    const yes = el('button', 'btn small', 'Undo');
    const no = el('button', 'btn small', 'Keep');
    yes.type = no.type = 'button';
    const row = el('span', 'row');
    row.append(yes, no);
    ask.append('The files go back to what they were before this answer. The conversation stays as it is: the model is told with your next message.', row);
    undo.addEventListener('click', () => { ask.hidden = false; undo.hidden = true; no.focus(); });
    no.addEventListener('click', () => { ask.hidden = true; undo.hidden = false; undo.focus(); });
    yes.addEventListener('click', async () => {
      yes.disabled = no.disabled = true;
      try {
        await api(`/api/projects/${encodeURIComponent(state.current)}/history/rewind`, { json: { undo: rec.commit } });
        ask.remove(); undo.remove();
      } catch (e) {
        ask.hidden = true; undo.hidden = false; yes.disabled = no.disabled = false;
        sysLine(e.message, true);
      }
    });
    line.append(undo, ask);
    return line;
  },

  // ----- In the project's options: what the history takes, and forgetting it -----
  async fillOptions(name) {
    this.askClear(false);
    const hint = $('opt-hist-hint'), clear = $('opt-hist-clear');
    const about = 'After each answer that changes files, the state of the project is kept, and you can go back to it: History, in the side panel. ';
    hint.textContent = about;
    clear.disabled = true;
    if (!name) return;
    let d;
    try { d = await api(`/api/projects/${encodeURIComponent(name)}/history`); }
    catch (e) { console.error(e); return; }
    if (options.project !== name) return;
    if (!d.available) { hint.textContent = d.reason; return; }
    hint.textContent = about + (d.total
      ? `${d.total === 1 ? '1 state' : d.total + ' states'} kept, ${this.size(d.bytes)} on disk. A backup does not hold the history.`
      : 'Nothing is kept yet.');
    clear.disabled = !d.total;
  },
  askClear(show) {
    $('opt-hist-confirm').hidden = !show;
    $('opt-hist-clear').setAttribute('aria-expanded', String(show));
    if (show) $('opt-hist-no').focus();
  },
  clear() {
    const name = options.project;
    options.run($('opt-hist-go'), async () => {
      await api(`/api/projects/${encodeURIComponent(name)}/history`, { method: 'DELETE' });
      await this.fillOptions(name);
      if (name === state.current && this.project === name) { this.close(); this.load(); }
      $('opt-form').focus();
    });
  },
};
