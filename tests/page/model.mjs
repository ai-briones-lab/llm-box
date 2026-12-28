// SPDX-License-Identifier: GPL-3.0-or-later
// node model.mjs PORT: a stand-in for llama.cpp's router whose model does what the message says.
//   say TEXT            answers TEXT                     story         writes words until it is stopped
//   write PATH: TEXT    calls the tool that writes       run COMMAND   calls the tool that runs a command, and answers its output
// A mail (bin/mail asks for JSON) gets a summary and a reply.
import http from 'node:http';

const text = (c) => (typeof c === 'string' ? c : (c || []).map((p) => p.text || '').join(''));
const json = (res, o) => { const b = JSON.stringify(o); res.writeHead(200, { 'content-type': 'application/json', 'content-length': Buffer.byteLength(b) }); res.end(b); };

http.createServer((req, res) => {
  const parts = [];
  req.on('data', (d) => parts.push(d));
  req.on('end', () => {
    if (req.url.startsWith('/models') || req.url.startsWith('/v1/models')) {
      return json(res, { data: [{ id: 'stand-in', status: { value: 'loaded', args: ['--ctx-size', '32768'] } }] });
    }
    if (!req.url.startsWith('/v1/chat/completions')) return json(res, { success: true });
    const ask = JSON.parse(Buffer.concat(parts)), last = ask.messages.at(-1);
    if (ask.response_format) {
      const said = { language: 'en', needs_reply: true, summary: 'The stand-in read this mail.', asks: ['an answer'], warning: '', reply: 'Thank you for your mail. [your answer]' };
      return json(res, { choices: [{ message: { role: 'assistant', content: JSON.stringify(said) }, finish_reason: 'stop' }] });
    }
    res.writeHead(200, { 'content-type': 'text/event-stream' });
    const send = (choices, usage) => res.write('data: ' + JSON.stringify({ id: 'x', object: 'chat.completion.chunk', model: 'stand-in', choices, usage }) + '\n\n');
    const delta = (d, why = null) => send([{ index: 0, delta: d, finish_reason: why }]);
    const end = (why) => { delta({}, why); send([], { prompt_tokens: 900, completion_tokens: 20, total_tokens: 920 }); res.end('data: [DONE]\n\n'); };
    delta({ role: 'assistant', content: '' });
    if (last.role === 'tool') { delta({ content: 'Tool said: ' + text(last.content).slice(0, 400) }); return end('stop'); }

    const said = text(last.content).trim(), tools = (ask.tools || []).map((t) => t.function);
    const call = (name, args) => { delta({ tool_calls: [{ index: 0, id: 'call' + Date.now(), type: 'function', function: { name, arguments: JSON.stringify(args) } }] }); end('tool_calls'); };
    const tool = (...names) => tools.find((t) => names.includes(t.name))?.name;
    let m;
    if ((m = said.match(/^write (\S+): ([^\n]*)/)) && tool('write', 'write_file')) return call(tool('write', 'write_file'), { path: m[1], content: m[2] + '\n' });
    if ((m = said.match(/^run ([^\n]*)/)) && tool('bash', 'run_command')) return call(tool('bash', 'run_command'), { command: m[1] });
    if (/^story/.test(said)) {
      let n = 0;
      const t = setInterval(() => delta({ content: `**word** ${++n} ` }), 50);
      return res.on('close', () => clearInterval(t));
    }
    m = said.match(/^say ([^\n]*)/);
    delta({ content: m ? m[1] : 'I have no such tool.' });
    end('stop');
  });
}).listen(+process.argv[2], '127.0.0.1');
