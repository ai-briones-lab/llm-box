// SPDX-License-Identifier: GPL-3.0-or-later
// What the microphone hears, as the box wants it: 16-bit samples, one channel, 16 kHz, a tenth of a
// second at a time. Runs in the browser's sound thread; voice.js takes the pieces.
class Pieces extends AudioWorkletProcessor {
  constructor() {
    super();
    this.step = sampleRate / 16000;
    this.at = 0;        // where the next sample is taken, counted from the start of this block
    this.last = 0;      // the last sample of the block before
    this.piece = new Int16Array(1600);
    this.n = 0;
    this.loudest = 0;
    this.port.onmessage = () => { this.flush(); this.port.postMessage('end'); };
  }
  flush() {
    if (!this.n) return;
    const sound = this.piece.slice(0, this.n).buffer;
    this.port.postMessage({ sound, loudest: this.loudest }, [sound]);
    this.n = 0;
    this.loudest = 0;
  }
  process(inputs) {
    const heard = inputs[0][0];
    if (!heard) return true;
    // Between two samples: a straight line. What is too high for 16 kHz was filtered out before.
    for (; this.at < heard.length; this.at += this.step) {
      const i = Math.floor(this.at), part = this.at - i;
      const a = i ? heard[i - 1] : this.last;
      const v = Math.max(-1, Math.min(1, a + (heard[i] - a) * part));
      this.loudest = Math.max(this.loudest, Math.abs(v));
      this.piece[this.n++] = Math.round(v * 32767);
      if (this.n === this.piece.length) this.flush();
    }
    this.at -= heard.length;
    this.last = heard[heard.length - 1];
    return true;
  }
}
registerProcessor('pieces', Pieces);
