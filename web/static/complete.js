// SPDX-License-Identifier: GPL-3.0-or-later
// llm-box: code completion in the editor on a person's own computer. In the dialog of the person:
// a key for the editor, and the lines to put into it. Before app.js, which calls init().
const completion = {
  turn: 0,  // only the last one asked for is drawn

  init() {
    $('ed-new').addEventListener('click', () => this.make());
    $('ed-end').addEventListener('click', () => this.end());
    $('ed-copy').addEventListener('click', () => this.copy());
  },
  async open() {
    const turn = ++this.turn;
    this.close();
    let info = null;
    if (can('complete')) try { info = await api('/api/complete'); } catch (e) { console.error(e); }
    if (turn !== this.turn) return;
    $('ed-set').hidden = !info || !info.on;
    if (!info) return;
    $('ed-plain').hidden = info.private;
    this.draw(info.key);
  },
  // The key does not stay in the page.
  close() {
    $('ed-made').hidden = true;
    for (const x of ['ed-lines', 'ed-address', 'ed-key']) $(x).value = '';
    this.say('');
  },
  draw(has) {
    $('ed-hint').textContent = has ? 'Your editor has a key for this box. Lost it, or a new computer? Make a new one: the old one ends.'
      : 'This box can suggest code while you type, in the editor on your own computer. For that your editor needs a key.';
    $('ed-new').textContent = has ? 'Make a new key' : 'Make a key for my editor';
    $('ed-end').hidden = !has;
  },
  say(text, bad) {
    $('ed-said').textContent = text;
    $('ed-said').className = bad ? 'error' : 'hint';
    $('ed-said').hidden = !text;
  },
  async make() {
    this.close();
    $('ed-new').disabled = true;
    try {
      const lines = await (await fetch('/static/complete.el')).text();
      const { key } = await api('/api/complete/key', { json: {} });
      const base = location.origin + '/complete';
      $('ed-lines').value = lines.replace('{ADDRESS}', base + '/v1/completions').replace('{KEY}', key);
      $('ed-address').value = base + '/infill';
      $('ed-key').value = key;
      this.draw(true);
      $('ed-made').hidden = false;
      $('ed-trust').hidden = location.protocol !== 'https:';
      $('ed-lines').setSelectionRange(0, 0);
      $('ed-lines').focus();
    } catch (e) { this.say(e.message, true); }
    $('ed-new').disabled = false;
  },
  async end() {
    this.close();
    try {
      await api('/api/complete/key', { method: 'DELETE' });
      this.draw(false);
      this.say('The key is withdrawn: your editor gets no more suggestions.');
      $('ed-new').focus();
    } catch (e) { this.say(e.message, true); }
  },
  // Without an encrypted connection the browser has no clipboard for a page, but this still works.
  copy() {
    $('ed-lines').select();
    const done = document.execCommand('copy');
    this.say(done ? 'Copied.' : 'Your browser does not let the page copy: the lines are selected, copy them with Ctrl+C.', !done);
  },
};
