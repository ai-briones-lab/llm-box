// SPDX-License-Identifier: GPL-3.0-or-later
// What a person does in the page, done in a real browser; tests/page/page.sh starts what it needs.
// Each group has a browser and projects of its own, so they run side by side and in any order.
import fs from 'node:fs';
import { launch, sleep } from './browser.mjs';

const { PAGE, DIR, MAIL_PORT } = process.env;
const id = (s) => `document.getElementById('${s}')`;
const shown = (s) => `${id(s)}.getClientRects().length > 0`;
const seen = (words) => `${id('messages')}.innerText.includes(${JSON.stringify(words)})`;
const byText = (within, words) => `[...document.querySelectorAll('${within}')].find((e) => e.textContent.includes(${JSON.stringify(words)}))`;
const byLabel = (within, label) => `[...document.querySelectorAll('${within}')].find((e) => (e.getAttribute('aria-label') || '').startsWith(${JSON.stringify(label)}))`;
let failed = 0;

async function signIn(b, name = 'demo', password = name + 'pass1') {
  await b.goto(PAGE + '/login');
  await b.fill('#name', name);
  await b.fill('#password', password);
  await b.key('Enter');
  await b.wait(`location.pathname === '/' && ${id('box-state')}?.textContent === 'Connected to the box'`);
}
async function ask(b, words) {
  await b.wait(`!${id('input')}.disabled`); // a project's first container takes a while
  await b.fill('#input', words);
  await b.key('Enter');
  await b.wait(`${id('input')}.value === ''`);
}
const idle = (b) => b.wait(`!${shown('stop-btn')}`);
async function newProject(b, name) {
  await b.click('#new-project');
  await b.fill('#opt-name', name);
  await b.click('#opt-save');
  await b.wait(`!${shown('options')} && ${id('current-project')}.textContent === '${name}'`);
}
const optionsOf = (b, name) => b.click(byLabel('.proj-row button', `Options of ${name}`));
const fileOf = (project, file) => fs.readFileSync(`${DIR}/projects/${project}/${file}`, 'utf8');
function same(what, want, got) { if (want !== got) throw new Error(`${what}: expected ${JSON.stringify(want)}, got ${JSON.stringify(got)}`); }

// What the browser of a group is started with besides.
const options = {
  voice: ['--use-fake-ui-for-media-stream', '--use-fake-device-for-media-stream', `--use-file-for-fake-audio-capture=${DIR}/tone.wav`, '--host-resolver-rules=MAP box.test 127.0.0.1'],
};

const groups = {
  async signin({ b, step, expected }) {
    await step('without signing in, the page is not shown', async () => {
      await b.goto(PAGE + '/');
      same('address', '/login', await b.eval('location.pathname'));
    });
    await step('a wrong password is refused and said', async () => {
      await b.fill('#name', 'demo'); await b.fill('#password', 'wrong');
      await b.key('Enter');
      await b.wait(shown('bad'));
      expected(/HTTP 401 \/login/);
    });
    await step('the right one opens the page', () => signIn(b));
    await step('signing out closes it, also for the way back', async () => {
      await b.click('#me-btn'); await b.click('#me-out');
      await b.wait('location.pathname === "/login"');
      await b.goto(PAGE + '/');
      same('address', '/login', await b.eval('location.pathname'));
    });
  },

  async project({ b, step }) {
    await signIn(b);
    await step('a new project opens, with its agent', () => newProject(b, 'work'));
    await step('the agent writes a file, and the page shows it', async () => {
      await ask(b, 'write index.html: <h1>first</h1>');
      await b.wait(seen('Tool said:'));
      same('file', '<h1>first</h1>\n', fileOf('work', 'index.html'));
      await b.click(byText('#messages button', 'Open index.html in preview'));
      await b.wait(`${shown('preview-frame')} && ${id('preview-frame')}.src.includes('/work/index.html')`);
      same('preview', '<h1>first</h1>\n', await b.eval(`fetch(${id('preview-frame')}.src, { credentials: 'omit' }).then((r) => r.text())`));
      await b.click('[data-tab="files"]');
      await b.wait(byText('#file-list button', 'index.html'));
    });
    await step('the terminal runs commands in the project', async () => {
      await b.click('[data-tab="terminal"]');
      await b.wait(`(document.querySelector('.xterm-rows')?.innerText || '').includes(':/work#')`);
      await b.click('#terminal');
      await b.type('echo $((6*7)) > sum.txt; ls');
      await b.key('Enter');
      await b.wait(`document.querySelector('.xterm-rows').innerText.replace(/\\s+/g, ' ').includes('ls index.html sum.txt')`);
      for (let i = 0; i < 50 && !fs.existsSync(`${DIR}/projects/work/sum.txt`); i++) await sleep(100);
      same('sum.txt', '42\n', fileOf('work', 'sum.txt'));
    });
    await step('a long answer stops when asked, and the next one is whole', async () => {
      await ask(b, 'story');
      await b.wait(seen('word 10'));
      await b.click('#stop-btn');
      await b.wait(seen('Stopped.'));
      await idle(b);
      const n = () => b.eval(`(${id('messages')}.innerText.match(/word \\d+/g) || []).length`);
      const at = await n(); await sleep(700);
      same('words after Stop', at, await n());
      await ask(b, 'say the next answer');
      await b.wait(`[...document.querySelectorAll('#messages .agent .text')].at(-1).innerText.trim() === 'the next answer'`);
    });
    await step('a message sent while the agent works waits, and can be cancelled', async () => {
      await ask(b, 'story');
      await b.wait(shown('stop-btn'));
      await ask(b, 'say never sent');
      await b.wait(`${shown('queued')} && ${id('queued')}.innerText.includes('say never sent')`);
      await b.click(byLabel('#queued button', 'Cancel') + ' || ' + byText('#queued button', 'Cancel'));
      await b.wait(`!${shown('queued')}`);
      await b.click('#stop-btn');
      await idle(b);
    });
    await step('two conversations of a project work at once', async () => {
      await ask(b, 'story');
      await b.wait(shown('stop-btn'));
      await b.click(byText('.proj .conv.add', 'New conversation'));
      await b.wait(`!${seen('word 1')}`);
      await ask(b, 'say from the second');
      await b.wait(`[...document.querySelectorAll('#messages .agent .text')].some((e) => e.innerText.trim() === 'from the second')`);
      await b.wait(`document.querySelectorAll('.proj .working').length === 1`);
      await b.click(`document.querySelector('.proj .conv .working').closest('.conv')`);
      await b.wait(shown('stop-btn'));
      await b.click('#stop-btn');
      await idle(b);
    });
    await step('a conversation is still there after a reload', async () => {
      await b.reload();
      await b.wait(seen('the next answer'));
    });
    await step('deleting the project asks for its name, then it is gone', async () => {
      await optionsOf(b, 'work');
      await b.click('#opt-delete');
      same('button without the name', true, await b.eval(`${id('opt-delete-go')}.disabled`));
      await b.fill('#opt-delete-name', 'work');
      await b.click('#opt-delete-go');
      await b.wait(`!${byText('.proj .name', 'work')}`);
      same('folder', false, fs.existsSync(`${DIR}/projects/work`));
    });
  },

  async history({ b, step }) {
    await signIn(b);
    await newProject(b, 'past');
    await step('each answer that changes files is kept', async () => {
      await ask(b, 'write a.txt: one'); await b.wait(`document.querySelectorAll('#messages .hist-line').length === 1`); await idle(b);
      await ask(b, 'write a.txt: two'); await b.wait(`document.querySelectorAll('#messages .hist-line').length === 2`); await idle(b);
      await b.click('[data-tab="history"]');
      await b.wait(`document.querySelectorAll('#history-list button[data-id]').length >= 2`);
    });
    await step('it shows what changed', async () => {
      await b.click('#history-list button[data-id]');
      await b.wait(`${id('history-body')}.innerText.includes('-one') && ${id('history-body')}.innerText.includes('+two')`);
    });
    await step('the files go back to an earlier state, and the model is told', async () => {
      await b.click(`document.querySelectorAll('#history-list button[data-id]')[1]`);
      await b.click(byText('.hist-back button', 'Go back to here'));
      await b.click(`[...document.querySelectorAll('.hist-ask button')].find((e) => e.textContent === 'Go back')`);
      await b.wait(seen('went back to an earlier state'));
      same('a.txt', 'one\n', fileOf('past', 'a.txt'));
      await ask(b, 'say hello');
      await b.wait(seen('the model was told that the files went back'));
    });
    await step('the project cannot reach its history', async () => {
      await ask(b, 'run ls /history 2>&1; echo end $?');
      await b.wait(`/No such file[\\s\\S]*end 2/.test(${id('messages')}.innerText)`);
    });
  },

  async backup({ b, step }) {
    await signIn(b);
    await newProject(b, 'keep');
    await ask(b, 'write notes.txt: worth keeping');
    await b.wait(seen('Tool said:'));
    await idle(b);
    const file = `${DIR}/keep.tar.gz`;
    await step('a backup is downloaded', async () => {
      await optionsOf(b, 'keep');
      await b.wait(shown('opt-backup'));
      const got = await b.eval(`fetch(${id('opt-backup')}.href).then((r) => r.ok ? r.arrayBuffer() : Promise.reject(r.status)).then((a) => btoa(String.fromCharCode(...new Uint8Array(a))))`);
      fs.writeFileSync(file, Buffer.from(got, 'base64'));
      await b.click('#opt-cancel');
    });
    const restore = async (name, from) => {
      await b.click('#new-project');
      await b.fill('#opt-name', name);
      await b.files('#opt-restore-file', [from]);
      await b.wait(`${id('opt-restore-name')}.textContent !== ''`);
      await b.click('#opt-save');
    };
    await step('and restored under another name, with its files and conversation', async () => {
      await restore('again', file);
      await b.wait(shown('opt-restored'));
      same('notes.txt', 'worth keeping\n', fileOf('again', 'notes.txt'));
      await b.click('#opt-close');
      await b.click(byText('.proj-open', 'again'));
      await b.wait(byText('.proj .conv', 'write notes.txt'));
    });
    await step('a file that is no backup is refused, and makes no project', async () => {
      fs.writeFileSync(`${DIR}/broken.tar.gz`, 'this is no backup');
      await restore('broken', `${DIR}/broken.tar.gz`);
      await b.wait(shown('opt-error'));
      same('folder', false, fs.existsSync(`${DIR}/projects/broken`));
      await b.click('#opt-cancel');
      return /HTTP 4\d\d \/api\//;
    });
    await step('new limits are saved, and the project starts again with them', async () => {
      await optionsOf(b, 'keep');
      await b.wait(`${id('opt-mem')}.value !== ''`);
      await b.fill('#opt-mem', '1.5');
      await b.click('#opt-save');
      await b.wait(`!${shown('options')}`);
      await optionsOf(b, 'keep');
      await b.wait(`${id('opt-mem')}.value === '1.5'`);
      await b.click('#opt-cancel');
    });
  },

  async chat({ b, step }) {
    await signIn(b);
    await step('a chat answers', async () => {
      await b.click('#mode-chat');
      await ask(b, 'say good morning');
      await b.wait(seen('good morning'));
      await idle(b);
      await b.wait(byText('.chat-row .conv', 'say good morning'));
    });
    await step('it is renamed', async () => {
      await b.click(byLabel('.chat-row button', 'Rename'));
      await b.wait(`document.activeElement.tagName === 'INPUT'`);
      await b.eval('document.activeElement.select()');
      await b.type('Morning');
      await b.key('Enter');
      await b.wait(byText('.chat-row .conv', 'Morning'));
    });
    await step('a file attached before the new chat has opened goes to the new chat', async () => {
      // Eight times: whether the old chat was still named when the file came depended on a few milliseconds.
      for (let i = 0; i < 8; i++) {
        await ask(b, 'say round ' + i);
        await b.wait(`[...document.querySelectorAll('#messages .agent .text')].at(-1)?.innerText.trim() === 'round ${i}'`);
        await idle(b);
        await b.eval(`{ ${id('new-chat')}.click(); attach.add([new File(['early'], 'early.txt')]); }`);
        await b.wait(`${id('attached')}.innerText.includes('early.txt') && !${id('attached')}.innerText.includes('sending')`);
        same('files of the new chat', 'uploads/early.txt', await b.eval(`fetch('/api/chat/files/' + state.sessionFile).then((r) => r.json()).then((d) => d.files.map((f) => f.path).join())`));
      }
    });
    await step('an attached file is read, and one the model makes is shown', async () => {
      await b.click('#new-chat');
      fs.writeFileSync(`${DIR}/list.txt`, 'apples and pears\n');
      await b.files('#attach-input', [`${DIR}/list.txt`]);
      await b.wait(`${id('attached')}.innerText.includes('list.txt') && !${id('attached')}.innerText.includes('sending')`);
      same('switch', 'true', await b.eval(`${id('files-switch')}.getAttribute('aria-checked')`));
      await ask(b, 'run cat uploads/list.txt | tee copy.txt');
      await b.wait(seen('Tool said: apples and pears') + ' || ' + `/Tool said:[\\s\\S]*apples and pears/.test(${id('messages')}.innerText)`);
      await b.wait(byText('.file-cards button', 'copy.txt'));
      await idle(b);
    });
    await step('there is no network there', async () => {
      await ask(b, `run node -e "fetch('${PAGE}').then(() => console.log('REACHED'), () => console.log('closed'))"`);
      await b.wait(`/Tool said:[\\s\\S]*closed/.test([...document.querySelectorAll('#messages .agent')].at(-1).innerText)`);
      await idle(b);
    });
    await step('it is deleted after a question', async () => {
      await b.click(byText('.chat-row .conv', 'Morning'));
      await b.click(byLabel('.chat-row.current button', 'Delete'));
      await b.click(byText('.chat-row button', 'Delete'));
      await b.wait(`!${byText('.chat-row .conv', 'Morning')}`);
    });
    await step('and the way back to the projects', async () => {
      await b.click('#mode-code');
      await b.wait(shown('new-project'));
    });
  },

  async people({ b, step, another }) {
    await signIn(b);
    await newProject(b, 'ours');
    const two = await another();
    await signIn(two, 'berta');
    const sees = byText('.proj .name', 'ours');
    await step("another account does not see a person's project", async () => {
      await two.wait(`${id('project-list')} && ${id('box-state')}.textContent === 'Connected to the box'`);
      same('project of another', false, await two.eval(`!!${sees}`));
      same('its address', 404, await two.eval(`fetch('/api/projects/ours/files?path=').then((r) => r.status)`));
      two.problems.length = 0;
    });
    await step('until it is shared', async () => {
      await optionsOf(b, 'ours');
      await b.click(`${byText('#opt-share-list label', 'berta')}.querySelector('input')`);
      await b.click('#opt-save');
      await b.wait(`!${shown('options')}`);
      await two.reload();
      await two.wait(`!!${sees}`);
    });
    await step('a new password needs the old one', async () => {
      const change = async (old) => {
        await two.fill('#me-old', old); await two.fill('#me-new', 'bertapass2'); await two.fill('#me-again', 'bertapass2');
        await two.click('#me-save');
        await two.wait(shown('me-said'));
        return two.eval(`${id('me-said')}.className`);
      };
      await two.click('#me-btn');
      same('with a wrong one', 'error', await change('nonsense'));
      two.problems.length = 0;
      await two.eval(`${id('me-said')}.hidden = true`);
      same('with the right one', 'hint', await change('bertapass1'));
    });
    const asks = (key) => two.eval(`fetch('/complete/infill', { method: 'POST', headers: { Authorization: 'Bearer ${key}' }, body: '{"input_prefix": "def "}' }).then((r) => r.status)`);
    const made = () => two.wait(shown('ed-made'));
    let key;
    await step('a key for the editor brings suggestions', async () => {
      await two.wait(shown('ed-new'));
      same('nothing to withdraw yet', false, await two.eval(shown('ed-end')));
      await two.click('#ed-new'); await made();
      key = await two.eval(`${id('ed-key')}.value`);
      const lines = await two.eval(`${id('ed-lines')}.value`);
      same('the lines have the address and the key', true, lines.includes(`"${PAGE}/complete/v1/completions"`) && lines.includes(`"${key}"`) && !lines.includes('{'));
      same('a request with it', 200, await asks(key));
      await two.click('#ed-copy'); await two.wait(shown('ed-said'));
    });
    await step('the key is not shown again', async () => {
      await two.click('#me-close'); await two.click('#me-btn');
      await two.wait(shown('ed-end'));
      same('its field', '', await two.eval(`${id('ed-key')}.value`));
      same('the lines', false, await two.eval(shown('ed-made')));
    });
    await step('withdrawn, it brings nothing', async () => {
      await two.click('#ed-end');
      await two.wait(`!${shown('ed-end')}`);
      same('a request with it', 401, await asks(key));
      two.problems.length = 0;
    });
  },

  async mail({ b, step }) {
    await signIn(b, 'demo');
    await step('a mailbox is connected and its mails are listed', async () => {
      await b.click('#mode-mail');
      await b.fill('#mail-address', 'anna@verein.example');
      await b.fill('#mail-password', 'anna-test');
      await b.click('.mail-more summary');
      await b.fill('#mail-host', '127.0.0.1');
      await b.fill('#mail-port', MAIL_PORT);
      await b.click(byText('.mail-setup button', 'Connect'));
      await b.wait(`document.querySelectorAll('.mail-row').length > 2`);
    });
    await step('a mail is read, and the reply goes to the drafts', async () => {
      await b.click('.mail-row');
      await b.click(byText('.mail-ask button', 'Summarise'));
      await b.wait(`${id('mail')}.innerText.includes('The stand-in read this mail.')`);
      await b.click(byText('#mail button', 'Put in Drafts'));
      await b.wait(`${id('mail')}.innerText.includes('Nothing was sent')`);
    });
    await step('disconnecting forgets it', async () => {
      await b.click(byText('#mail-list button', 'Disconnect'));
      await b.click(byText('#mail button', 'Disconnect'));
      await b.wait(shown('mail-address'));
    });
  },

  async voice({ b, step }) {
    const text = () => b.eval(`${id('input')}.value`);
    const pressed = `${id('mic-btn')}.getAttribute('aria-pressed')`;
    await signIn(b);
    // Not in a chat: the list of chats is the chat group's, and a new one would move what it clicks on.
    await newProject(b, 'spoken');
    await b.wait(`!${id('input')}.disabled`);
    await step('what is said appears in the message while it is spoken, at the cursor', async () => {
      await b.fill('#input', 'Hello  world');
      await b.eval(`${id('input')}.setSelectionRange(6, 6)`);
      await b.click('#mic-btn');
      await b.wait(`${id('voice-state')}.textContent === 'Listening'`);
      await b.wait(`/^Hello auto s1 s2( s\\d+)* tone \\d+ world$/.test(${id('input')}.value)`);
      same('the button', 'true', await b.eval(pressed));
    });
    await step('the sound arrives at the right speed', async () => {
      const seconds = async () => +/s(\d+) tone/.exec(await text())[1];
      const [at, from] = [await seconds(), Date.now()];
      await sleep(5000);
      const heard = await seconds() - at, real = (Date.now() - from) / 1000;
      if (Math.abs(heard - real) > 1.3) throw new Error(`${heard} s of sound in ${real} s`);
      // The tone is on for two thirds of the time.
      const tones = [];
      for (let i = 0; i < 20; i++) { tones.push(+/tone (\d+)/.exec(await text())[1]); await sleep(150); }
      const most = Math.max(...tones);
      if (most < 900 || most > 1100) throw new Error(`the highest of ${tones} is not 1000 Hz`);
    });
    await step('typing meanwhile stays, and the words go on after it', async () => {
      await b.eval(`(() => { const t = ${id('input')}; t.value = 'typed '; t.setSelectionRange(6, 6); t.dispatchEvent(new Event('input', { bubbles: true })); })()`);
      await b.wait(`/^typed .*s\\d+ s\\d+ tone/.test(${id('input')}.value)`);
    });
    await step('stopping writes the last words, and the microphone is let go', async () => {
      await b.click('#mic-btn');
      await b.wait(`${pressed} === 'false'`);
      if (!(await text()).endsWith('the last word')) throw new Error(`the message is "${await text()}"`);
      same('bar', false, await b.eval(shown('voice-bar')));
      same('microphone', null, await b.eval('voice.now'));
      same('note', false, await b.eval(shown('voice-note')));
    });
    await step('Enter while listening sends the message with the last words', async () => {
      await b.fill('#input', '');
      await b.eval(`(() => { const s = ${id('voice-lang')}; s.value = 'de'; s.dispatchEvent(new Event('change')); })()`);
      await b.eval(`${id('input')}.value = ''`);
      await b.click('#mic-btn');
      await b.wait(`${id('input')}.value.startsWith('de s1')`);
      await b.key('Enter');
      await b.wait(`${id('input')}.value === '' && /de s1.*, the last word/.test(${id('messages')}.innerText)`);
      await idle(b);
    });
    await step('over an unencrypted connection it says what is missing', async () => {
      await b.goto(PAGE.replace('127.0.0.1', 'box.test') + '/login');
      await b.fill('#name', 'demo'); await b.fill('#password', 'demopass1');
      await b.key('Enter');
      await b.wait(`location.pathname === '/' && ${id('box-state')}?.textContent === 'Connected to the box'`);
      await b.click(byText('.proj .name', 'spoken'));
      await b.click(byText('.proj .conv', 'the last word'));
      await b.wait(`!${id('input')}.disabled`);
      await b.click('#mic-btn');
      await b.wait(`${shown('voice-note')} && ${id('voice-note')}.textContent.includes('llm-box https on')`);
      same('the button', 'false', await b.eval(pressed));
    });
  },

  // Every view at the width of a desk and of a phone, light and dark: nothing wider than the screen,
  // nothing shown that the page hides, no text the colour of what is behind it.
  async looks({ b, step }) {
    const check = async (view) => {
      const wrong = await b.eval(`(() => {
        const out = [], over = document.documentElement.scrollWidth - document.documentElement.clientWidth;
        if (over > 0) out.push('wider than the screen by ' + over + ' px');
        for (const e of document.querySelectorAll('[hidden]')) if (getComputedStyle(e).display !== 'none') out.push('hidden, and shown: ' + (e.id || e.className));
        const rgb = (c) => (c.match(/[\\d.]+/g) || []).map(Number);
        const light = ([r, g, b]) => { const f = (v) => ((v /= 255) <= 0.04045 ? v / 12.92 : ((v + 0.055) / 1.055) ** 2.4); return 0.2126 * f(r) + 0.7152 * f(g) + 0.0722 * f(b); };
        for (const e of document.querySelectorAll('button, p, h2, h3, label, span, input, textarea, div.text')) {
          if (!e.getClientRects().length || e.disabled || e.closest('.xterm, .sr, [aria-hidden=true]')) continue;
          if (![...e.childNodes].some((n) => n.nodeType === 3 && n.data.trim())) continue;
          let at = e, back = [];
          while (at && !(back.length && (back[3] ?? 1) === 1)) { back = rgb(getComputedStyle(at).backgroundColor); if (back[3] === 0) back = []; at = at.parentElement; }
          if (back.length < 3 || (back[3] ?? 1) < 1) continue;
          const a = light(rgb(getComputedStyle(e).color)), z = light(back), ratio = (Math.max(a, z) + 0.05) / (Math.min(a, z) + 0.05);
          if (ratio < 3) out.push('hard to read (' + ratio.toFixed(1) + '): ' + e.textContent.trim().slice(0, 40));
        }
        return out;
      })()`);
      await b.shot(`${DIR}/shots/${view}.png`);
      if (wrong.length) throw new Error(`${view}: ${[...new Set(wrong)].slice(0, 6).join('; ')}`);
    };
    const all = async (name) => {
      for (const [width, height] of [[1440, 900], [390, 844]]) {
        for (const scheme of ['light', 'dark']) {
          await b.size(width, height); await b.scheme(scheme); await sleep(350);
          await check(`${name}-${width}-${scheme}`);
        }
      }
      await b.size(1440, 900); await b.scheme('light'); await sleep(200);
    };
    await step('the sign-in', async () => { await b.goto(PAGE + '/login'); await all('login'); });
    await signIn(b);
    await step('the page without a project', () => all('start'));
    await newProject(b, 'looks');
    await step('a conversation with a tool, a table and a long word', async () => {
      await ask(b, 'write page.html: <p>x</p>');
      await b.wait(seen('Tool said:')); await idle(b);
      await ask(b, `say ${'long'.repeat(60)}`);
      await b.wait(`document.querySelectorAll('#messages .agent').length >= 3`); await idle(b);
      await all('conversation');
    });
    for (const tab of ['files', 'preview', 'terminal', 'history']) {
      await step(`the panel: ${tab}`, async () => {
        if (!await b.eval(shown('panel'))) await b.click('#panel-btn');
        await b.click(`[data-tab="${tab}"]`);
        await all('panel-' + tab);
      });
    }
    await step('the options of a project', async () => { await optionsOf(b, 'looks'); await all('options'); await b.click('#opt-cancel'); });
    await step('the account', async () => { await b.click('#me-btn'); await b.click('#ed-new'); await b.wait(shown('ed-made')); await all('account'); await b.click('#me-close'); });
    await step('a chat', async () => {
      await b.click('#mode-chat');
      await b.wait(`!${id('input')}.disabled`);
      await all('chat');
    });
  },
};

async function group(name) {
  const lines = [], browsers = [], from = Date.now();
  let steps = 0, bad = 0;
  const another = async () => { const b = await launch(`${DIR}/browser-${name}-${browsers.length}`, options[name]); browsers.push(b); return b; };
  let allowed = [];
  const step = async (what, does) => {
    steps++;
    // A step may give back the refusals it wanted; whatever else the browser complained of is a failure.
    const also = await does();
    if (also instanceof RegExp) allowed.push(also);
    const problems = browsers.flatMap((b) => b.problems.splice(0)).filter((p) => !allowed.some((a) => a.test(p)));
    allowed = [];
    if (problems.length) throw new Error(`the browser says: ${[...new Set(problems)].slice(0, 4).join(' | ')}`);
    lines.push(`ok   ${name}: ${what}`);
  };
  let now = 'the start';
  const said = (what, does) => { now = what; return step(what, does); };
  try {
    const b = await another();
    await groups[name]({ b, step: said, another, expected: (r) => allowed.push(r) });
  } catch (e) {
    bad = 1;
    lines.push(`FAIL ${name}: ${now}: ${e.message}`);
    for (const [i, b] of browsers.entries()) try { await b.shot(`${DIR}/shots/failed-${name}-${i}.png`); } catch { /* the browser is gone */ }
  }
  for (const b of browsers) b.close();
  failed += bad;
  console.log(`${lines.join('\n')}\n     ${name}: ${steps} steps in ${Math.round((Date.now() - from) / 1000)} s`);
}

let wanted = process.argv.slice(2);
if (!wanted.length) wanted = Object.keys(groups).filter((g) => g !== 'mail' || MAIL_PORT);
for (const g of wanted) if (!groups[g]) { console.log(`FAIL no group ${g}: ${Object.keys(groups).join(' ')}`); process.exit(1); }
// Five at a time: more only wait for each other's containers.
const left = [...wanted].sort((a, b) => (b === 'looks') - (a === 'looks'));
await Promise.all(Array.from({ length: 5 }, async () => { while (left.length) await group(left.shift()); }));
process.exit(failed ? 1 : 0);
