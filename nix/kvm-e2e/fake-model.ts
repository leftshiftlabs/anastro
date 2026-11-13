// The KVM end-to-end lane's model (§16.3): an OpenAI-compatible Chat
// Completions server, linked as an `openai-api-key` account with a plain-http
// base URL, so threads' model calls go through the inference gateway (§17.3)
// without a provider. It answers from a script in the conversation's latest
// user message, one step per line:
//
//   <tool> <json arguments>   call the tool
//   say <text>                answer with the text, ending the turn
//
// Each reply takes the next step: the step after as many as there are
// assistant replies since that message. Once the steps run out it answers
// `done`, with the last tool result. Lines that are neither are ignored, so a
// steering message replaces what was left of the one before.
//
//   node fake-model.ts   (ANASTRO_E2E_MODEL_PORT, default 7480)

import { createServer } from "node:http";

type Part = { type: string; text?: string };
type Message = {
  role: string;
  content?: string | Part[] | null;
  tool_calls?: { id: string; function: { name: string; arguments: string } }[];
};

const port = Number(process.env.ANASTRO_E2E_MODEL_PORT ?? 7480);
const KEY = "e2e-model-key";
let calls = 0;

const text = (c: Message["content"]) =>
  typeof c === "string" ? c : (c ?? []).map((p) => p.text ?? "").join("");

type Step = { tool: string; args: string } | { say: string };

function next(messages: Message[]): Step {
  let user = -1;
  for (let i = messages.length - 1; i >= 0; i--) {
    if (messages[i]!.role === "user") {
      user = i;
      break;
    }
  }
  const steps: Step[] = [];
  for (const line of text(messages[user]?.content).split("\n").map((l) => l.trim())) {
    const say = /^say (.*)$/.exec(line);
    if (say) {
      steps.push({ say: say[1]! });
      continue;
    }
    const call = /^([a-z_]+) (\{.*\})$/.exec(line);
    if (call) steps.push({ tool: call[1]!, args: call[2]! });
  }
  const after = messages.slice(user + 1);
  const replies = after.filter((m) => m.role === "assistant").length;
  if (replies < steps.length) return steps[replies]!;
  const last = after.filter((m) => m.role === "tool").at(-1);
  return { say: `done${last ? `: ${text(last.content)}` : ""}` };
}

function chunk(id: string, model: string, delta: object, finish: string | null, usage?: object) {
  const body = {
    id,
    object: "chat.completion.chunk",
    created: Math.floor(Date.now() / 1000),
    model,
    choices: usage ? [] : [{ index: 0, delta, finish_reason: finish }],
    ...(usage ? { usage } : {}),
  };
  return `data: ${JSON.stringify(body)}\n\n`;
}

function reply(model: string, messages: Message[], stream: boolean): Response {
  const step = next(messages);
  const id = `chatcmpl-e2e-${++calls}`;
  const usage = { prompt_tokens: 10 * messages.length, completion_tokens: 5, total_tokens: 10 * messages.length + 5 };
  const message =
    "say" in step
      ? { role: "assistant", content: step.say }
      : {
          role: "assistant",
          content: null,
          tool_calls: [{ id: `call_${calls}`, type: "function", function: { name: step.tool, arguments: step.args } }],
        };
  const finish = "say" in step ? "stop" : "tool_calls";
  console.log(`${id}: ${messages.length} messages -> ${JSON.stringify(step)}`);
  if (!stream) {
    return Response.json({
      id,
      object: "chat.completion",
      created: Math.floor(Date.now() / 1000),
      model,
      choices: [{ index: 0, message, finish_reason: finish }],
      usage,
    });
  }
  const delta =
    "say" in step
      ? { role: "assistant", content: step.say }
      : { role: "assistant", tool_calls: [{ index: 0, ...message.tool_calls![0] }] };
  const body =
    chunk(id, model, delta, null) + chunk(id, model, {}, finish) + chunk(id, model, {}, null, usage) + "data: [DONE]\n\n";
  return new Response(body, { headers: { "content-type": "text/event-stream" } });
}

async function handle(req: Request): Promise<Response> {
  const url = new URL(req.url);
  if (req.headers.get("authorization") !== `Bearer ${KEY}`) {
    return Response.json({ error: { message: "bad key", type: "invalid_request_error" } }, { status: 401 });
  }
  if (req.method === "GET" && url.pathname === "/v1/models") {
    return Response.json({ object: "list", data: [{ id: "e2e", object: "model", owned_by: "e2e" }] });
  }
  if (req.method === "POST" && url.pathname === "/v1/chat/completions") {
    const body = (await req.json()) as { model: string; messages: Message[]; stream?: boolean };
    return reply(body.model, body.messages, body.stream === true);
  }
  return new Response("not found", { status: 404 });
}

createServer(async (req, res) => {
  const chunks: Buffer[] = [];
  for await (const chunk of req) chunks.push(chunk);
  const r = await handle(
    new Request(`http://127.0.0.1:${port}${req.url}`, {
      method: req.method,
      headers: req.headers as Record<string, string>,
      body: chunks.length > 0 ? Buffer.concat(chunks) : undefined,
    }),
  );
  res.writeHead(r.status, Object.fromEntries(r.headers));
  res.end(Buffer.from(await r.arrayBuffer()));
}).listen(port, "127.0.0.1", () => console.log(`fake model on http://127.0.0.1:${port}/v1 (key ${KEY})`));
