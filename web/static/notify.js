// SPDX-License-Identifier: GPL-3.0-or-later
// Says that an agent has finished, to a person who is not looking at the page. The name of the
// browser's tab always says it. The bell in the top bar adds a short sound and, where the
// browser lets a page do it (only on https or on the box itself, not at an address of the local
// network), a notification of the system. Loaded before app.js, which calls it.
'use strict';

const done = {
  BASE: document.title,
  names: [],        // what finished since the person last looked
  busy: null,       // the projects at work, as the server last said
  chats: null,      // the conversations at work in the open project: its name, then their files
  said: {},         // when each project was last announced
  audio: null,

  init() {
    $('bell-btn').addEventListener('click', () => this.toggle());
    for (const [on, ev] of [[window, 'focus'], [document, 'visibilitychange']]) on.addEventListener(ev, () => { if (this.looking()) this.seen(); });
    // A browser plays no sound before the person has touched the page once since it was loaded.
    const ready = () => { if (this.on()) this.sound(false); };
    for (const ev of ['pointerdown', 'keydown']) window.addEventListener(ev, ready, { once: true });
    this.show();
  },
  on: () => prefs.get('llmbox-bell') === 'on',
  looking: () => document.visibilityState === 'visible' && document.hasFocus(),
  system: () => window.isSecureContext && 'Notification' in window,

  // ----- The bell -----
  show() {
    const b = $('bell-btn'), on = this.on();
    b.setAttribute('aria-pressed', String(on));
    $('bell-ico').setAttribute('href', on ? '#i-bell' : '#i-bell-off');
    b.title = on ? 'You are told when the agent finishes' : 'Tell me when the agent finishes';
  },
  async toggle() {
    const on = !this.on();
    prefs.set('llmbox-bell', on ? 'on' : null);
    this.show();
    if (!on) { this.note('Off: only the name of the browser\u2019s tab says when the agent has finished.'); return; }
    this.sound(true);
    let how = 'a sound';
    let more = '';
    if (this.system()) {
      let answer = Notification.permission;
      try { if (answer === 'default') answer = await Notification.requestPermission(); } catch (_) { /* as it was */ }
      if (answer === 'granted') how = 'a sound and a notification';
      else more = ' Your browser does not allow notifications for this page.';
    }
    if (this.on()) this.note(`On: ${how} when the agent finishes while you look elsewhere. Keep this page open.${more}`);
  },
  note(text) {
    const n = $('bell-note');
    clearTimeout(this.timer);
    n.textContent = text;
    n.hidden = false;
    this.timer = setTimeout(() => { n.hidden = true; }, 7000);
  },

  // ----- What the page learns -----
  // The conversation on the screen: its agent has nothing more to do. One the person stopped is no news.
  settled(rec) {
    if (!rec.aborted) this.tell(state.current);
  },
  // The other conversations of the open project, each time one starts or ends.
  otherChats(project, chats) {
    const now = chats.filter((c) => c.working && c.file).map((c) => c.file);
    const was = this.chats && this.chats.project === project ? this.chats.files : [];
    this.chats = { project, files: now };
    if (was.some((f) => !now.includes(f) && f !== state.sessionFile)) this.tell(project);
  },
  // The other projects, each time the page asks the server.
  projects(busy) {
    const was = this.busy || [];
    this.busy = busy;
    for (const name of was) if (!busy.includes(name) && name !== state.current) this.tell(name);
  },

  // ----- Saying it -----
  tell(project) {
    if (!project || this.looking()) return;
    // The same end can be learnt in two ways.
    if (Date.now() - (this.said[project] || 0) < 2000) return;
    this.said[project] = Date.now();
    const name = project === CHAT ? 'Chat' : project;
    if (!this.names.includes(name)) this.names.push(name);
    document.title = `\u2713 Finished: ${this.names.join(', ')}`;
    if (!this.on()) return;
    this.sound(true);
    if (!this.system() || Notification.permission !== 'granted') return;
    try {
      const n = new Notification(project === CHAT ? 'Your chat has its answer' : `The agent has finished in ${project}`, { tag: 'llm-box-' + project });
      n.onclick = () => { window.focus(); n.close(); };
    } catch (_) { /* phones: not from a page */ }
  },
  seen() {
    this.names = [];
    document.title = this.BASE;
  },
  // Two soft notes, made here: no file to load. `play` false only makes the browser ready for it.
  sound(play) {
    try {
      this.audio = this.audio || new AudioContext();
      const a = this.audio;
      if (a.state === 'suspended') a.resume().catch(() => {});
      if (!play) return;
      [[660, 0], [880, 0.16]].forEach(([hz, at]) => {
        const o = a.createOscillator(), g = a.createGain(), t = a.currentTime + at;
        o.frequency.value = hz;
        g.gain.setValueAtTime(0.0001, t);
        g.gain.exponentialRampToValueAtTime(0.12, t + 0.02);
        g.gain.exponentialRampToValueAtTime(0.0001, t + 0.35);
        o.connect(g).connect(a.destination);
        o.start(t);
        o.stop(t + 0.4);
      });
    } catch (_) { /* no sound here */ }
  },
};
