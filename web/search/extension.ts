// SPDX-License-Identifier: GPL-3.0-or-later
// llm-box: the chat's online search, as Pi sees it. Two tools, web_search and web_fetch.
//
// This runs inside the chat's container, which has no network. It decides nothing and
// reaches nothing but one Unix socket of the page's server (LLMBOX_SEARCH_SOCKET): each call
// is handed over as it is, with the conversation it belongs to, and the server's answer is
// given to the model. Whether there are tools for a message, how many calls an answer may
// make, which addresses are opened and from where: all of that is the server's, out of the
// reach of the model and of whatever a web page says.
import { request } from "node:http";

const SOCKET = process.env.LLMBOX_SEARCH_SOCKET || "";
const TOOLS = ["web_search", "web_fetch"];

function ask(path: string, body: object, signal?: AbortSignal): Promise<any> {
  return new Promise((resolve, reject) => {
    if (!SOCKET) return reject(new Error("no socket"));
    const text = JSON.stringify(body);
    const req = request(
      {
        socketPath: SOCKET,
        path,
        method: "POST",
        headers: { "Content-Type": "application/json", "Content-Length": Buffer.byteLength(text) },
        timeout: 120000,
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

export default function (pi: any) {
  // Before each answer: the server says whether this message gets the tools. Without its
  // word there are none, and the model is not told of any.
  pi.on("before_agent_start", async (_event: any, ctx: any) => {
    let turn: any = {};
    try { turn = await ask("/turn", { session: session(ctx) }); } catch (_) { turn = {}; }
    if (turn.search === true) {
      pi.setActiveTools(TOOLS);
      if (typeof turn.prompt === "string") return { systemPrompt: turn.prompt };
    } else {
      pi.setActiveTools([]);
    }
  });

  const tool = (name: string, label: string, description: string, key: string, what: string) => {
    pi.registerTool({
      name,
      label,
      description,
      parameters: {
        type: "object",
        properties: { [key]: { type: "string", description: what } },
        required: [key],
        additionalProperties: false,
      },
      async execute(_id: string, params: any, signal: AbortSignal | undefined, _onUpdate: any, ctx: any) {
        let answer: any;
        try {
          answer = await ask(name === "web_search" ? "/search" : "/fetch", { session: session(ctx), [key]: String(params[key] ?? "") }, signal);
        } catch (e: any) {
          answer = { text: "Online search does not answer on this box right now. Tell the user, and answer from what you know only if you say so.", error: true, details: { refused: true } };
        }
        return {
          content: [{ type: "text", text: String(answer.text ?? "") }],
          details: answer.details ?? {},
          isError: answer.error === true,
        };
      },
    });
  };
  tool(
    "web_search",
    "Search online",
    "Search the web. Returns a few results, each with a title, an address and a short snippet. Use a few plain words, like in a search engine.",
    "query",
    "The words to search for",
  );
  tool(
    "web_fetch",
    "Read a page",
    "Read one web page as text. Only opens an address the user wrote or that web_search or web_fetch returned, written exactly as it was given.",
    "url",
    "The address of the page, starting with https:// or http://",
  );
}
