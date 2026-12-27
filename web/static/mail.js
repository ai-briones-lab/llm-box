// SPDX-License-Identifier: GPL-3.0-or-later
// llm-box: Mail, beside Chat and Code. The mails of the person's own mailbox on the left; on the
// right one of them, what the model says it wants, and a reply to change and put among the
// mailbox's drafts. Nothing here can send. Before app.js, which calls init().
const mailbox = {
  info: null,    // /api/mail: { address, private }
  mails: null,   // the list; null: not loaded
  count: 30,
  open: null,    // the id of the mail shown
  seen: {},      // id -> { mail, hint, busy, read, reply, said, bad, putting }: kept while the page is open
  listError: '',
  turn: 0,       // of the list: only the last one asked for is drawn

  init() {
    $('mode-mail').addEventListener('click', () => this.enter());
    $('mail-again').addEventListener('click', () => this.load());
  },

  async enter() {
    if (state.mode === 'mail') return;
    lastProject.keep();
    const kept = prefs.get('llmbox-panel');
    showPanel(false);
    prefs.set('llmbox-panel', kept);
    chat.close();
    state.current = null;
    state.sessionFile = null;
    state.chats = [];
    $('panel-btn').hidden = true;
    cfiles.leave();
    showMode('mail');
    try { history.replaceState(null, '', '#_mail'); } catch (_) { /* ignore */ }
    this.title();
    await this.start();
  },
  async start() {
    this.say('Loading…');
    this.drawList();
    try { this.info = await api('/api/mail'); } catch (e) { this.info = null; this.drawList(); this.say(e.message, true); return; }
    if (!this.info.address) { this.drawList(); this.drawSetup(); return; }
    this.draw();
    if (!this.mails) await this.load();
  },
  title() {
    const it = this.seen[this.open];
    $('current-project').textContent = 'Mail';
    $('title-sep').hidden = !it;
    $('current-conv').textContent = it ? it.subject || 'No subject' : '';
    $('current-conv').classList.remove('phone-only');
    $('net-chip').hidden = true;
  },
  say(text, bad) { $('mail').replaceChildren(el('p', bad ? 'error' : 'hint', text)); },

  // ----- The list -----
  async load() {
    if (!this.info || !this.info.address) return;
    const turn = ++this.turn;
    $('mail-again').disabled = true;
    this.listError = '';
    this.drawList(true);
    try {
      const got = (await api(`/api/mail/list?n=${this.count}`)).mails;
      if (turn !== this.turn) return;
      this.mails = got;
    } catch (e) {
      if (turn !== this.turn) return;
      this.listError = e.message;
    }
    $('mail-again').disabled = false;
    this.drawList();
  },
  drawList(loading) {
    const list = $('mail-list'), connected = !!(this.info && this.info.address);
    const focused = list.contains(document.activeElement) ? document.activeElement.dataset.key : null;
    $('mail-again').hidden = !connected;
    const out = [];
    if (connected) {
      out.push(el('div', 'side-label', this.info.address));
      if (this.listError) out.push(el('p', 'error', this.listError));
      if (this.mails && !this.mails.length) out.push(el('p', 'side-note', 'No mail in the inbox.'));
      else if (this.mails) {
        const ul = el('ul', 'tree');
        for (const m of this.mails) {
          const li = el('li'), b = el('button', 'mail-row');
          b.type = 'button';
          b.dataset.key = m.id;
          if (String(m.id) === String(this.open)) b.setAttribute('aria-current', 'true');
          const top = el('span', 'top');
          top.append(el('span', 'who', senderName(m.from)), el('span', 'when', this.day(m.date)));
          b.append(top, el('span', 'subj', m.subject || 'No subject'));
          b.addEventListener('click', () => this.show(m));
          li.append(b);
          ul.append(li);
        }
        out.push(ul);
        if (this.mails.length >= this.count && this.count < 200) {
          const more = el('button', 'conv add', 'Older mails');
          more.type = 'button';
          more.disabled = !!loading;
          more.dataset.key = 'more';
          more.addEventListener('click', () => { this.count = Math.min(200, this.count + 30); this.load(); });
          out.push(more);
        }
      }
      if (loading) out.push(el('p', 'side-note', 'Looking into the mailbox…'));
      else if (this.mails) {
        const off = el('button', 'conv add', 'Disconnect this mailbox');
        off.type = 'button';
        off.dataset.key = 'off';
        off.addEventListener('click', () => { drawer(false); this.askOff(); });
        out.push(off);
      }
    }
    list.replaceChildren(...out);
    const again = focused && [...list.querySelectorAll('[data-key]')].find((e) => e.dataset.key === focused);
    if (again) again.focus();
  },
  day(iso) {
    const d = new Date(iso);
    return iso && !isNaN(d) ? shortDate(d / 1000) : '';
  },

  // ----- One mail -----
  async show(m) {
    drawer(false);
    this.open = m.id;
    const it = this.seen[m.id] = this.seen[m.id] || { id: m.id, subject: m.subject, hint: '' };
    this.drawList();
    this.draw();
    $('mail-scroll').scrollTop = 0;
    if (it.mail || it.loading) return;
    it.loading = true;
    it.bad = '';
    try { it.mail = await api(`/api/mail/${m.id}`); } catch (e) { it.bad = e.message; }
    it.loading = false;
    this.drawIf(it);
  },
  drawIf(it) { if (state.mode === 'mail' && String(this.open) === String(it.id)) this.draw(); },
  // Asks the model. It goes on when the person looks at another mail meanwhile.
  async read(it) {
    it.busy = true;
    it.bad = it.said = '';
    this.draw();
    try {
      const got = await api(`/api/mail/${it.id}/read`, { json: { hint: it.hint } });
      it.read = got;
      it.reply = got.reply;
    } catch (e) { it.bad = e.message; }
    it.busy = false;
    this.drawIf(it);
  },
  async put(it) {
    it.putting = true;
    it.bad = it.said = '';
    this.draw();
    try {
      const got = await api(`/api/mail/${it.id}/draft`, { json: { text: it.reply } });
      it.said = `It is in "${got.folder}" of your mailbox, to ${got.to}. Nothing was sent: read it there and send it with your mail program.`;
    } catch (e) { it.bad = e.message; }
    it.putting = false;
    this.drawIf(it);
  },
  draw() {
    this.title();
    const it = this.seen[this.open];
    if (!it) {
      const box = el('div', 'empty-state');
      const pick = el('button', 'btn phone-only', 'Show the mails');
      pick.type = 'button';
      pick.addEventListener('click', () => drawer(true));
      box.append(el('h2', null, 'Mail'), el('p', null, 'Choose a mail. The model on your box says what it wants and writes a reply for you to change. It never sends anything.'), pick);
      $('mail').replaceChildren(box);
      return;
    }
    const out = [el('h2', 'mail-subject', it.subject || 'No subject')];
    if (it.mail) {
      const d = new Date(it.mail.date);
      out.push(el('p', 'hint', `From ${it.mail.from}${it.mail.date && !isNaN(d) ? ', ' + d.toLocaleString() : ''}`));
    }
    if (it.loading) out.push(el('p', 'hint', 'Opening…'));
    if (it.mail) out.push(...this.model(it));
    if (it.bad) { const p = el('p', 'error', it.bad); p.setAttribute('role', 'alert'); out.push(p); }
    if (it.mail) out.push(...this.original(it));
    $('mail').replaceChildren(...out);
  },
  warnings(list) { return list.map((w) => el('p', 'mail-warn', w)); },
  model(it) {
    const out = [], r = it.read;
    if (r) {
      const said = el('section', 'mail-said');
      said.setAttribute('aria-label', 'What the model says of this mail');
      said.append(el('p', null, r.summary));
      if (r.asks.length) {
        const ul = el('ul');
        ul.append(...r.asks.map((a) => el('li', null, a)));
        said.append(el('h3', null, 'It asks'), ul);
      }
      out.push(said, ...this.warnings(r.warnings));
      if (!r.reply) out.push(el('p', 'hint', 'It needs no reply, says the model. To write one all the same, say below what to answer.'));
      else {
        const label = el('label', 'mail-label', `The reply, to ${r.to}`), box = el('textarea', 'field mail-reply');
        box.id = 'mail-reply';
        label.htmlFor = box.id;
        box.rows = 12;
        box.value = it.reply;
        const put = this.button('btn primary', it.putting ? 'Putting it there…' : 'Put in Drafts', () => this.put(it));
        put.disabled = !!(it.busy || it.putting) || !it.reply.trim();
        box.disabled = !!(it.busy || it.putting);
        box.addEventListener('input', () => { it.reply = box.value; put.disabled = !it.reply.trim(); });
        const line = el('div', 'mail-line');
        line.append(put, el('span', 'hint', 'Nothing is sent: you do that with your mail program.'));
        out.push(label, box, line);
      }
      if (it.said) { const p = el('p', 'mail-done', it.said); p.setAttribute('role', 'status'); out.push(p); }
    }
    const form = el('form', 'mail-ask');
    const label = el('label', 'mail-label', 'What do you want to answer? In your own words, or leave it empty.'), hint = el('input', 'field');
    hint.id = 'mail-hint';
    label.htmlFor = hint.id;
    hint.maxLength = 2000;
    hint.value = it.hint;
    hint.placeholder = 'yes, Tuesday at 10 suits us';
    hint.disabled = !!it.busy;
    hint.addEventListener('input', () => { it.hint = hint.value; });
    const go = el('button', r ? 'btn' : 'btn primary', r ? 'Write it again' : 'Summarise and write a reply');
    go.type = 'submit';
    go.disabled = !!(it.busy || it.putting);
    form.append(label, hint, go);
    form.addEventListener('submit', (ev) => { ev.preventDefault(); if (!it.busy) this.read(it); });
    out.push(form);
    if (it.busy) {
      const p = el('p', 'hint mail-busy'), spin = el('span', 'working');
      spin.setAttribute('aria-hidden', 'true');
      p.setAttribute('role', 'status');
      p.append(spin, 'The model reads the mail. This can take a minute; you can look at others meanwhile.');
      out.push(p);
    }
    return out;
  },
  original(it) {
    const out = [el('h3', 'mail-part', 'The mail')];
    // The model's answer repeats these.
    if (!it.read) out.push(...this.warnings(it.mail.warnings));
    if (it.mail.files.length) out.push(el('p', 'hint', `Attached, and not read: ${it.mail.files.join(', ')}`));
    out.push(el('pre', 'mail-text', it.mail.text || 'No text.'));
    return out;
  },
  button(cls, text, does) {
    const b = el('button', cls, text);
    b.type = 'button';
    b.addEventListener('click', does);
    return b;
  },

  // ----- The mailbox -----
  drawSetup() {
    this.title();
    const form = el('form', 'mail-setup');
    form.noValidate = true;
    form.append(el('h2', 'mail-subject', 'Connect your mailbox'),
      el('p', 'hint', 'The model on this box then says what a mail wants and writes a reply into your Drafts folder. It has no way to send, and changes nothing else in your mailbox.'));
    if (!this.info.private) {
      form.append(el('p', 'mail-warn', 'This page is not encrypted: a password typed here could be read by others on the network, so the box does not take it. Whoever looks after the box turns encryption on with: sudo llm-box https on'));
      $('mail').replaceChildren(form);
      return;
    }
    const field = (id, text, type, auto) => {
      const label = el('label', 'mail-label', text), input = el('input', 'field');
      input.id = id;
      label.htmlFor = id;
      input.type = type;
      input.autocomplete = auto;
      return [label, input];
    };
    const [al, address] = field('mail-address', 'Mail address', 'email', 'email');
    const [pl, password] = field('mail-password', 'Password of the mailbox', 'password', 'off');
    const more = el('details', 'mail-more'), sum = el('summary', null, 'The server, when it is not found by itself');
    const [hl, host] = field('mail-host', 'IMAP server (empty: imap. and what follows the @)', 'text', 'off');
    const [ol, port] = field('mail-port', 'Port (993, or 143 with STARTTLS)', 'text', 'off');
    const [ul, user] = field('mail-user', 'User name (empty: the mail address)', 'text', 'off');
    port.inputMode = 'numeric';
    more.append(sum, hl, host, ol, port, ul, user);
    const bad = el('p', 'error'), go = el('button', 'btn primary', 'Connect');
    bad.setAttribute('role', 'alert');
    bad.hidden = true;
    go.type = 'submit';
    form.append(al, address, pl, password, more,
      el('p', 'hint', 'Some providers want an "app password", made in the settings of your account there, instead of your usual one. The password is kept on the box, in a file that the other accounts cannot reach; whoever looks after the box could read it. Disconnecting deletes it. A mail server inside your own network cannot be reached from here.'),
      bad, go);
    form.addEventListener('submit', async (ev) => {
      ev.preventDefault();
      const n = port.value.trim();
      const wrong = !address.value.trim() ? ['Type your mail address.', address] : !password.value ? ['Type the password of the mailbox.', password]
        : n && !/^\d{1,5}$/.test(n) ? ['The port is a number.', port] : null;
      bad.hidden = !wrong;
      if (wrong) { bad.textContent = wrong[0]; wrong[1].focus(); return; }
      go.disabled = true;
      go.textContent = 'Connecting…';
      try {
        await api('/api/mail', { method: 'PUT', json: { address: address.value.trim(), password: password.value, host: host.value.trim(), port: n ? Number(n) : null, user: user.value.trim() } });
        this.forget();
        if (state.mode === 'mail') await this.start();
      } catch (e) {
        bad.textContent = e.message;
        bad.hidden = false;
        go.disabled = false;
        go.textContent = 'Connect';
      }
    });
    $('mail').replaceChildren(form);
    address.focus();
  },
  forget() { this.mails = null; this.open = null; this.seen = {}; this.count = 30; this.listError = ''; this.turn++; $('mail-again').disabled = false; },
  askOff() {
    this.open = null;
    this.drawList();
    this.title();
    const box = el('div', 'empty-state'), line = el('div', 'mail-line');
    line.append(this.button('btn danger', 'Disconnect', async () => {
      try { await api('/api/mail', { method: 'DELETE' }); } catch (e) { this.say(e.message, true); return; }
      this.forget();
      if (state.mode === 'mail') await this.start();
    }), this.button('btn', 'Keep it', () => this.draw()));
    box.append(el('h2', null, 'Disconnect this mailbox?'), el('p', null, 'The box forgets its password. Your mails and drafts stay where they are, with your provider.'), line);
    $('mail').replaceChildren(box);
    line.firstChild.focus();
  },
};
// "Name <address>": the name, or the address when there is none.
const senderName = (from) => (from.match(/^\s*"?([^"<]+?)"?\s*</) || [null, from])[1];
