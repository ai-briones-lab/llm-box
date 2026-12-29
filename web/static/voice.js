// SPDX-License-Identifier: GPL-3.0-or-later
// llm-box: speaking instead of typing. The microphone's sound goes to the box, whose own model
// writes the words into the message box while they are spoken; nothing is sent to the model
// before the person sends it. Before app.js, which says when.
'use strict';

const voice = {
  installed: false,
  now: null,       // what is being listened to: { ws, stream, context, node, waiting, ended, ... }
  heard: '',       // every word of this recording so far
  skip: 0,         // how much of them stands in the message for good: the person wrote on after it
  before: '', after: '',  // the message around the words

  async load() {
    try { this.installed = (await api('/api/voice')).on; } catch (e) { console.error(e); return; }
    this.draw();
  },
  draw() {
    const b = $('mic-btn'), on = !!this.now;
    b.hidden = !this.installed || !can('voice');
    b.disabled = $('input').disabled && !on;
    b.setAttribute('aria-pressed', String(on));
    b.title = on ? 'Stop listening' : 'Speak instead of typing';
    b.setAttribute('aria-label', b.title);
    $('voice-bar').hidden = !on;
    if (b.hidden && on) this.cancel();
  },
  say(text) {
    $('voice-note').textContent = text || '';
    $('voice-note').hidden = !text;
  },
  // Why the browser gives no microphone, in words that help.
  why(e) {
    if (!window.isSecureContext) return 'Browsers allow the microphone only over an encrypted connection. Whoever looks after the box can turn it on: sudo llm-box https on';
    if (!navigator.mediaDevices || !window.AudioWorkletNode) return 'This browser gives the page no microphone.';
    if (e && e.name === 'NotAllowedError') return 'The microphone is not allowed for this page: allow it in the browser (beside the address), then try again.';
    if (e && e.name === 'NotFoundError') return 'No microphone was found on this device.';
    return `The microphone does not start${e ? `: ${e.message}` : '.'}`;
  },

  async start() {
    if (this.now) return;
    this.say('');
    if (!window.isSecureContext || !navigator.mediaDevices || !window.AudioWorkletNode) { this.say(this.why()); return; }
    const mine = this.now = { waiting: [], ready: false };
    this.anchor();
    $('voice-state').textContent = 'Starting…';
    this.draw();
    try {
      mine.stream = await navigator.mediaDevices.getUserMedia({ audio: { channelCount: 1, echoCancellation: true, noiseSuppression: true, autoGainControl: true } });
      if (this.now !== mine) { this.release(mine); return; }
      mine.context = new AudioContext();
      await mine.context.audioWorklet.addModule('/static/voice-worklet.js');
      if (this.now !== mine) { this.release(mine); return; }
      let from = mine.context.createMediaStreamSource(mine.stream);
      // 16 kHz carries nothing above 8: left in, it would come back as noise.
      for (const Q of [0.54, 1.31]) {
        const low = new BiquadFilterNode(mine.context, { type: 'lowpass', frequency: 7000, Q });
        from.connect(low);
        from = low;
      }
      mine.node = new AudioWorkletNode(mine.context, 'pieces', { numberOfOutputs: 0, channelCount: 1, channelCountMode: 'explicit' });
      mine.node.port.onmessage = (ev) => this.sound(mine, ev.data);
      from.connect(mine.node);
      mine.context.resume();
      // The microphone was unplugged, or taken back in the browser.
      mine.stream.getAudioTracks()[0].addEventListener('ended', () => { if (this.now === mine) this.stop(); });
    } catch (e) {
      this.release(mine);
      if (this.now === mine) { this.now = null; this.draw(); this.say(this.why(e)); }
      return;
    }
    this.connect(mine);
  },
  connect(mine) {
    const ws = mine.ws = new WebSocket(wsUrl(`/api/voice/listen?language=${encodeURIComponent($('voice-lang').value)}`));
    ws.binaryType = 'arraybuffer';
    ws.onopen = () => {
      for (const s of mine.waiting.splice(0)) ws.send(s);
    };
    ws.onmessage = (ev) => {
      if (this.now !== mine) return;
      const m = JSON.parse(ev.data);
      if (m.error) { this.finish(mine); this.say(m.error); return; }
      if (m.ready) { mine.ready = true; if (!mine.ending) $('voice-state').textContent = 'Listening'; return; }
      this.write(m.text, m.more);
      if (m.end) this.finish(mine);
    };
    ws.onclose = () => {
      if (this.now !== mine) return;
      this.finish(mine);
      this.say('The connection to the box was lost: what was written so far stays.');
    };
  },
  sound(mine, piece) {
    const open = mine.ws && mine.ws.readyState === WebSocket.OPEN;
    if (piece === 'end') { if (open) mine.ws.send('end'); else mine.waiting.push('end'); return; }
    if (open) mine.ws.send(piece.sound); else mine.waiting.push(piece.sound);
    $('voice-level').style.transform = `scaleX(${Math.min(1, piece.loudest * 1.6).toFixed(2)})`;
  },

  // ----- The words in the message -----
  // They go where the cursor is. What the person types while speaking stays: from there on the
  // new words follow the cursor.
  anchor() {
    const t = $('input');
    this.before = t.value.slice(0, t.selectionStart);
    this.after = t.value.slice(t.selectionEnd);
    this.skip = this.heard.length;
  },
  write(text, more) {
    const t = $('input');
    this.heard = text + more;
    let said = this.heard.slice(this.skip);
    if (!said) { if (t.value === this.before + this.after) return; }
    if (/^\s*$/.test(this.before) || /\s$/.test(this.before)) said = said.trimStart();
    else if (said && !this.skip && !/^\s/.test(said)) said = ` ${said}`;
    const gap = said && this.after && !/^\s/.test(this.after) && !/\s$/.test(said) ? ' ' : '';
    t.value = this.before + said + gap + this.after;
    const at = this.before.length + said.length;
    t.setSelectionRange(at, at);
    fitInput();
    t.scrollTop = this.after ? t.scrollTop : t.scrollHeight;
  },

  // ----- The end -----
  // Finished: the last words are waited for. Resolves when they stand in the message.
  stop() {
    const mine = this.now;
    if (!mine) return Promise.resolve();
    if (!mine.ending) {
      mine.ending = new Promise((ok) => { mine.done = ok; });
      $('voice-state').textContent = 'Writing the last words…';
      if (mine.node) mine.node.port.postMessage('end');
      else this.finish(mine);
      if (mine.stream) for (const t of mine.stream.getTracks()) t.stop();
    }
    return mine.ending;
  },
  // Not wanted any more: what is written stays, what comes is dropped.
  cancel() { if (this.now) this.finish(this.now); },
  finish(mine) {
    if (this.now === mine) { this.now = null; this.heard = ''; this.skip = 0; this.draw(); }
    this.release(mine);
    if (mine.done) mine.done();
  },
  release(mine) {
    if (mine.stream) for (const t of mine.stream.getTracks()) t.stop();
    if (mine.context && mine.context.state !== 'closed') mine.context.close();
    if (mine.ws) mine.ws.close();
  },

  init() {
    $('mic-btn').addEventListener('click', () => { if (this.now) this.stop(); else this.start(); $('input').focus(); });
    const kept = prefs.get('llmbox-voice-lang');
    if (kept && [...$('voice-lang').options].some((o) => o.value === kept)) $('voice-lang').value = kept;
    $('voice-lang').addEventListener('change', async () => {
      prefs.set('llmbox-voice-lang', $('voice-lang').value);
      if (this.now) { await this.stop(); this.start(); }
    });
    $('input').addEventListener('input', () => { if (this.now) this.anchor(); });
    // Sent while listening: with the last words in it.
    $('composer').addEventListener('submit', (ev) => {
      if (!this.now) return;
      ev.preventDefault();
      ev.stopImmediatePropagation();
      if (!this.now.sending) {
        this.now.sending = true;
        this.stop().then(() => $('composer').requestSubmit());
      }
    });
    window.addEventListener('keydown', (ev) => { if (ev.key === 'Escape' && this.now) this.stop(); });
  },
};
