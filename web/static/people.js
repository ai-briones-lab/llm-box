// SPDX-License-Identifier: GPL-3.0-or-later
// llm-box: who is signed in (the name at the foot of the side panel, and its dialog), and with
// whom a project is shared (in the options of a project). Before app.js, which says when.
const people = {
  me: null,      // /api/me: name, admin, others ({id, name})
  shared: [],    // the ids a project is shared with in the open options, or ['*']; saved with Save
  opener: null,

  async load() {
    try { this.me = await api('/api/me'); } catch (e) { console.error(e); return; }
    $('me-name').textContent = this.me.name;
    $('me-btn').hidden = this.me.box;
    $('me-role').textContent = this.me.admin ? 'You look after this box: you may do what it keeps for admins.' : '';
    $('me-role').hidden = !this.me.admin;
  },
  several() { return !!this.me && this.me.others.length > 0; },

  // ----- The dialog of the person -----
  open() {
    this.opener = document.activeElement;
    $('me-form').reset();
    this.say('');
    completion.open();
    $('me-title').textContent = this.me.name;
    $('me').hidden = false;
    $('me-form').focus();
  },
  close() {
    if ($('me').hidden) return;
    $('me').hidden = true;
    completion.close();
    if (this.opener) this.opener.focus();
  },
  say(text, good) {
    $('me-said').textContent = text;
    $('me-said').className = good ? 'hint' : 'error';
    $('me-said').hidden = !text;
  },
  async password() {
    const now = $('me-old').value, next = $('me-new').value;
    if (next.length < 8) { this.say('The new password must have at least 8 characters.'); $('me-new').focus(); return; }
    if (next !== $('me-again').value) { this.say('The two new passwords are not the same.'); $('me-again').focus(); return; }
    $('me-save').disabled = true;
    try {
      await api('/api/me/password', { json: { old: now, new: next } });
      $('me-form').reset();
      this.say('Your password is changed. Your other browsers have to sign in again.', true);
      completion.open();  // the key of an editor ended with the old one
    } catch (e) { this.say(e.message); $('me-old').focus(); }
    $('me-save').disabled = false;
  },

  // ----- Sharing, in the options of a project -----
  startSharing(p) {
    this.shared = p ? [...p.shared] : [];
    this.fillSharing(p);
  },
  fillSharing(p) {
    $('opt-share-set').hidden = !this.several() && !(p && !p.mine);
    if (!p) return;
    const may = p.mine || p.owner === null;
    $('opt-share-hint').textContent = !may ? `This project belongs to ${p.owner}, who shares it with you.`
      : p.owner === null ? 'The account it belonged to is gone. Share it with somebody, so that it is found again.'
        : 'Only you see this project, until you share it. Who you share it with sees its files and conversations, and can work in it as you do.';
    const box = (id, name) => {
      const label = el('label', 'share'), input = el('input');
      input.type = 'checkbox';
      input.checked = this.shared.includes(id);
      input.disabled = !may || (id !== '*' && this.shared.includes('*'));
      input.addEventListener('change', () => {
        this.shared = id === '*' ? (input.checked ? ['*'] : [])
          : input.checked ? [...this.shared, id] : this.shared.filter((x) => x !== id);
        this.fillSharing(p);
        const again = [...$('opt-share-list').querySelectorAll('input')].find((i) => i.value === id);
        if (again) again.focus();
      });
      input.value = id;
      label.append(input, name);
      return label;
    };
    $('opt-share-list').hidden = !may;
    $('opt-share-list').replaceChildren(box('*', 'Everybody with an account'),
      ...(this.me ? this.me.others : []).map((o) => box(o.id, o.name)));
  },
  sharingChanged(p) {
    return (p.mine || p.owner === null) && JSON.stringify([...this.shared].sort()) !== JSON.stringify([...p.shared].sort());
  },
};
