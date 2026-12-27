// SPDX-License-Identifier: GPL-3.0-or-later
// llm-box: what a chat's model can do beyond talking, as Pi sees it. Two tools for the online
// search (web_search, web_fetch) and four for the chat's own folder (run_command, read_file, write_file, edit_file).
//
// This runs inside the chat space's container, beside Pi, which has no network and no tool
// of its own (--no-builtin-tools, and none of the names here is the name of a tool of Pi).
// It decides nothing, runs nothing and reaches nothing but one Unix socket of the page's
// server (LLMBOX_CHAT_SOCKET): each call is handed over as it is, with the conversation it
// belongs to, and the server's answer is given to the model. Whether a message gets tools
// and which, how many searches an answer may make, which addresses are opened and from
// where, in which folder a file is written and in which container a command runs: all of
// that is the server's, out of the reach of the model and of whatever a web page or a file
// says.
import { request } from "node:http";

const SOCKET = process.env.LLMBOX_CHAT_SOCKET || "";
const SEARCH = ["web_search", "web_fetch"];
const FILES = ["run_command", "read_file", "write_file", "edit_file"];

function ask(path: string, body: object, signal?: AbortSignal, seconds = 120): Promise<any> {
  return new Promise((resolve, reject) => {
    if (!SOCKET) return reject(new Error("no socket"));
    const text = JSON.stringify(body);
    const req = request(
      {
        socketPath: SOCKET,
        path,
        method: "POST",
        headers: { "Content-Type": "application/json", "Content-Length": Buffer.byteLength(text) },
        timeout: seconds * 1000,
        signal,
      },
      (res) => {
        let data = "";
        res.setEncoding("utf8");
        res.on("data", (chunk) => { data += chunk; });
        res.on("end", () => {
          try { resolve(JSON.parse(data)); } catch (e) { reject(e); }
        });
      },
    );
    req.on("timeout", () => req.destroy(new Error("no answer in time")));
    req.on("error", reject);
    req.end(text);
  });
}

const session = (ctx: any): string => String(ctx.sessionManager.getSessionFile() || "").split("/").pop() || "";

const result = (answer: any) => ({
  content: [{ type: "text", text: String(answer.text ?? "") }],
  details: answer.details ?? {},
  isError: answer.error === true,
});

export default function (pi: any) {
  // Before each answer: the server says which tools this message gets. Without its word
  // there are none, and the model is not told of any.
  pi.on("before_agent_start", async (_event: any, ctx: any) => {
    let turn: any = {};
    try { turn = await ask("/turn", { session: session(ctx) }); } catch (_) { turn = {}; }
    const tools = [...(turn.search === true ? SEARCH : []), ...(turn.files === true ? FILES : [])];
    pi.setActiveTools(tools);
    if (tools.length && typeof turn.prompt === "string") return { systemPrompt: turn.prompt };
  });

  const text = (description: string) => ({ type: "string", description });

  const search = (name: string, label: string, description: string, key: string, what: string) => {
    pi.registerTool({
      name,
      label,
      description,
      parameters: { type: "object", properties: { [key]: text(what) }, required: [key], additionalProperties: false },
      async execute(_id: string, params: any, signal: AbortSignal | undefined, _onUpdate: any, ctx: any) {
        let answer: any;
        try {
          answer = await ask(name === "web_search" ? "/search" : "/fetch", { session: session(ctx), [key]: String(params[key] ?? "") }, signal);
        } catch (e: any) {
          answer = { text: "Online search does not answer on this box right now. Tell the user, and answer from what you know only if you say so.", error: true, details: { refused: true } };
        }
        return result(answer);
      },
    });
  };
  search(
    "web_search",
    "Search online",
    "Search the web. Returns a few results, each with a title, an address and a short snippet. Use a few plain words, like in a search engine.",
    "query",
    "The words to search for",
  );
  search(
    "web_fetch",
    "Read a page",
    "Read one web page as text. Only opens an address the user wrote or that web_search or web_fetch returned, written exactly as it was given.",
    "url",
    "The address of the page, starting with https:// or http://",
  );

  // The chat's folder. One call after the other: a file is written before the command that
  // needs it runs.
  const files = (name: string, label: string, description: string, properties: object, required: string[]) => {
    pi.registerTool({
      name,
      label,
      description,
      executionMode: "sequential",
      parameters: { type: "object", properties, required, additionalProperties: false },
      async execute(_id: string, params: any, signal: AbortSignal | undefined, _onUpdate: any, ctx: any) {
        let answer: any;
        try {
          answer = await ask("/tool", { session: session(ctx), tool: name, args: params ?? {} }, signal, 360);
        } catch (e: any) {
          answer = { text: signal?.aborted ? "Stopped." : "The folder of this chat does not answer on this box right now. Tell the user.", error: true, details: { refused: true } };
        }
        return result(answer);
      },
    });
  };
  const path = text("Path of the file in the chat's folder, like notes.md or out/data.csv");
  files(
    "run_command",
    "Run a command",
    "Run a shell command in the chat's folder and return what it prints. Linux with python3 (also docx, openpyxl), node and soffice (soffice --headless --convert-to pdf FILE makes a PDF of a document); nothing can be installed and there is no Internet. Only files in that folder are kept. Nothing keeps running after the command ends.",
    { command: text("The command, as for bash"), timeout: { type: "number", description: "Seconds before it is stopped (60 if left out, at most 300)" } },
    ["command"],
  );
  files("read_file", "Read a file", "Read a file of the chat's folder: text, PDF (also scanned), Word (.docx), Excel (.xlsx) or LibreOffice (.odt, .ods).",
    { path, page: { type: "number", description: "For a long file: the page or part to start at (1 if left out)" } }, ["path"]);
  files(
    "write_file",
    "Write a file",
    "Write a file in the chat's folder: a new one, or the whole of one that is there. Folders are made as needed. For .docx, .odt or .pdf give Markdown as content, for .xlsx or .ods a table in CSV (formulas like =SUM(B2:B5); a line # Name starts a sheet): a real document is made of it.",
    { path, content: text("The whole content of the file") },
    ["path", "content"],
  );
  files(
    "edit_file",
    "Change a file",
    "Replace one piece of a text, Word or LibreOffice file; the rest keeps its look. oldText must be in the file exactly once. In a spreadsheet oldText is the cell, like B3 or Sheet!B3 (or A5:C6, then one line a row with | between cells), and newText its new value or formula alone.",
    { path, oldText: text("The exact text to replace"), newText: text("The text to put in its place") },
    ["path", "oldText", "newText"],
  );
}
