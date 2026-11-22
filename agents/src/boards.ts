// Board tools (docs/board-automation.md §3, §4): the agent reads and runs its
// project's boards through apid with the thread's token, as the thread's
// person. A supervised thread asks a person before it moves, starts,
// messages or stops anything; reading, filing drafts and step done don't
// ask. apid refuses them all in a project whose boards are off.
import type { Context } from "@earendil-works/chord";
import {
  defineExtension,
  defineTool,
  section,
  type Extension,
  type JsonObject,
  type ToolExecutionApi,
  type ToolExecutionResult,
} from "@earendil-works/pi-durable";
import { arr, bool, int, obj, oneOf, opt, str } from "@earendil-works/pi-schema";
import type { components } from "./anastrod/cluster";
import type { Cluster } from "./anastrod/client";
import { gate, text, type ThreadInfo, ToolError, type ToolDeps, unwrap } from "./tools";

type Board = components["schemas"]["Board"];
type Card = components["schemas"]["Card"];

/** A project's boards as its threads' tokens read them; "off" when its boards are off, undefined until known. */
export type BoardsState = "off" | Board[];

export async function boardsState(deps: ToolDeps, thread: string, timeoutMs = 5_000): Promise<BoardsState | undefined> {
  try {
    const res = await deps.cluster(thread).GET("/v1/threads/{id}/board", {
      params: { path: { id: thread } },
      signal: AbortSignal.timeout(timeoutMs),
    });
    if (res.response.status === 409) return "off";
    return res.data?.boards;
  } catch {
    return undefined;
  }
}

/** The prompt's section on boards: none when they're off, unknown, or the project has none. */
export function boardsPrompt(state: BoardsState | undefined): string | undefined {
  if (state === undefined || state === "off" || state.length === 0) return undefined;
  const list = state.map((b) => `${b.name} (${b.columns.map((c) => (c.events || c.step ? `${c.name}*` : c.name)).join(" → ")})`).join("; ");
  return (
    `This project has boards, shared columns of cards its people and agents work through: ${list}. A column ` +
    "marked * has workflow settings. Use board_list to read its events; an auto-start entry action starts a draft. A card is a " +
    "thread, or a draft until it starts. Use board_list and board_get to see them, board_add to file work as a " +
    "draft, and board_move, board_start, board_message and board_stop to run cards, which a person may have to " +
    "approve. board_read shows what a card's thread said, and board_depend makes a card wait for others. When this thread is a card and you've finished its " +
    "column's step, call board_step_done with a short summary of what you did, or with verdict blocked and why " +
    "when you can't finish it. When this thread is a card in a column without a step, nothing moves it for you: " +
    "board_move it yourself as the work goes, into the column for work under way when you start, and on to the " +
    "one for review when you hand it back. Don't delete or archive anything: people do that."
  );
}

const STEP = { sent: "step sent", running: "step running", done: "step done" } as const;

/** One card, as a line. */
export function cardLine(c: Card): string {
  const parts = [c.thread ? (c.thread.archived_at ? "archived" : c.thread.status) : "draft"];
  if (c.step) parts.push(STEP[c.step]);
  if (c.blocked) parts.push(`blocked: ${c.blocked}`);
  const waiting = (c.depends_on ?? []).filter((d) => !d.done);
  if (waiting.length) parts.push(`waits for ${waiting.map((d) => d.card).join(", ")}`);
  if (c.review) parts.push(`review: ${c.review.state}`);
  if (c.issue) parts.push(`issue ${c.issue.key}${c.issue.closed ? " closed" : ""}`);
  if (c.queued) parts.push("queued");
  for (const pr of c.pull_requests ?? []) parts.push(`${pr.repo}#${pr.number}${pr.state ? ` ${pr.state}` : ""}${pr.checks ? `, checks ${pr.checks}` : ""}`);
  return `- ${c.id} ${c.title} (${parts.join(", ")})`;
}

export function boardTools(deps: ToolDeps, state: (project: string) => BoardsState | undefined = () => undefined): Extension {
  const run = <A extends JsonObject>(
    body: (a: A, info: ThreadInfo, cluster: Cluster, api: ToolExecutionApi, context: Context) => Promise<ToolExecutionResult>,
  ) => {
    return async (args: A, api: ToolExecutionApi, context: Context): Promise<ToolExecutionResult> => {
      const info = deps.thread(api.conversationId);
      if (info === undefined) return text("this conversation isn't a thread", true);
      try {
        return await body(args, info, deps.cluster(info.thread), api, context);
      } catch (error) {
        if (error instanceof ToolError) return text(error.message, true);
        throw error;
      }
    };
  };
  const path = (info: ThreadInfo, card: string) => ({ path: { id: info.thread, card } });
  const changed = (verb: string, r: { card: Card; step_error?: string | null }) =>
    text(`${verb}: ${cardLine(r.card).slice(2)}${r.step_error ? `\nThe column's step wasn't sent: ${r.step_error}` : ""}`);

  const tools = [
    defineTool({
      name: "board_list",
      description: "List the project's boards and their columns, with each column's step, and the cards this thread is.",
      parameters: obj({}),
      replay: "safe",
      execute: run(async (_a, info, cluster, _api, context) => {
        const r = await unwrap(await cluster.GET("/v1/threads/{id}/board", { params: { path: { id: info.thread } }, signal: context.abortSignal }));
        if (!r.boards.length) return text("The project has no boards.");
        const lines = r.boards.map(
          (b) =>
            `${b.name} (${b.id}):\n` +
            b.columns
              .map((c) => `  - ${c.name} (${c.cards} cards)${c.step ? `: step "${c.step.prompt.slice(0, 120)}", ${c.events ? "explicit events below" : c.step.advance === "when_done" ? "then the next column" : "then stays"}` : ""}${c.events ? `; events ${JSON.stringify(c.events)}` : ""}`)
              .join("\n"),
        );
        for (const c of r.cards) lines.push(`This thread is the card ${c.card} "${c.title}" on ${c.board_name}, in ${c.column_name}${c.step ? `, ${STEP[c.step]}` : ""}.`);
        return text(lines.join("\n\n"));
      }),
    }),
    defineTool({
      name: "board_get",
      description: "A board's cards, column by column: each card's ID, title, its thread's status, its step and pull requests.",
      parameters: obj({
        board: str({ description: "the board's name or ID" }),
        column: opt(str({ description: "only this column's cards (its name or ID)" })),
      }),
      replay: "safe",
      execute: run(async (a, info, cluster, _api, context) => {
        const d = await unwrap(
          await cluster.GET("/v1/threads/{id}/board/boards/{board}", {
            params: { path: { id: info.thread, board: a.board }, query: a.column ? { column: a.column } : {} },
            signal: context.abortSignal,
          }),
        );
        const out = d.board.columns
          .filter((col) => d.cards.some((c) => c.column === col.id) || !a.column)
          .map((col) => {
            const cards = d.cards.filter((c) => c.column === col.id);
            return `${col.name}:\n${cards.length ? cards.map(cardLine).join("\n") : "  (no cards)"}`;
          });
        return text(`${d.board.name}\n\n${out.join("\n\n")}`);
      }),
    }),
    defineTool({
      name: "board_add",
      description:
        "File a card on one of the project's boards: a draft in its first column unless you name another. With " +
        "start it starts a thread for it at once, as a column with a step does to every card entering it.",
      parameters: obj({
        board: str({ description: "the board's name or ID" }),
        title: str({ minLength: 1, maxLength: 200 }),
        description: opt(str({ description: "Markdown: what to do and why" })),
        column: opt(str({ description: "a column's name or ID" })),
        start: opt(bool()),
        depends_on: opt(arr(str(), { description: "IDs of cards it waits for: it can't start or leave its column until they're done" })),
      }),
      execute: run(async (a, info, cluster, api, context) => {
        if (a.start) {
          const denied = await gate(deps, info, api, context, {
            tool: "board_add",
            summary: `start a card on ${a.board}${a.column ? ` in ${a.column}` : ""}: ${a.title}`,
            args: a,
            subject: a.board,
          });
          if (denied) return denied;
        }
        const r = await unwrap(
          await cluster.POST("/v1/threads/{id}/board/cards", {
            params: { path: { id: info.thread } },
            body: {
              board: a.board,
              title: a.title,
              start: a.start ?? false,
              ...(a.description !== undefined ? { description: a.description } : {}),
              ...(a.column !== undefined ? { column: a.column } : {}),
              ...(a.depends_on?.length ? { depends_on: a.depends_on } : {}),
            },
            signal: context.abortSignal,
          }),
        );
        return changed(a.start ? "started" : "filed", r);
      }),
    }),
    defineTool({
      name: "board_update",
      description: "Edit a card's title or description.",
      parameters: obj({ card: str({ description: "the card's ID" }), title: opt(str({ minLength: 1, maxLength: 200 })), description: opt(str()) }),
      execute: run(async (a, info, cluster, _api, context) => {
        const c = await unwrap(
          await cluster.PATCH("/v1/threads/{id}/board/cards/{card}", {
            params: path(info, a.card),
            body: { ...(a.title !== undefined ? { title: a.title } : {}), ...(a.description !== undefined ? { description: a.description } : {}) },
            signal: context.abortSignal,
          }),
        );
        return text(`updated: ${cardLine(c).slice(2)}`);
      }),
    }),
    defineTool({
      name: "board_move",
      description: "Move a card of the project's boards to another column of its board, which runs that column's step.",
      parameters: obj({
        card: str({ description: "the card's ID" }),
        column: str({ description: "the column's name or ID" }),
        position: opt(int({ minimum: 0, description: "0 is the top; the end by default" })),
      }),
      execute: run(async (a, info, cluster, api, context) => {
        const denied = await gate(deps, info, api, context, { tool: "board_move", summary: `move card ${a.card} to ${a.column}`, args: a, subject: a.column });
        if (denied) return denied;
        const r = await unwrap(
          await cluster.POST("/v1/threads/{id}/board/cards/{card}/move", {
            params: path(info, a.card),
            body: { column: a.column, ...(a.position !== undefined ? { position: a.position } : {}) },
            signal: context.abortSignal,
          }),
        );
        return changed(`moved to ${a.column}`, r);
      }),
    }),
    defineTool({
      name: "board_start",
      description: "Start a draft card: a thread for it, with its column's step if it has one.",
      parameters: obj({ card: str({ description: "the card's ID" }) }),
      execute: run(async (a, info, cluster, api, context) => {
        const denied = await gate(deps, info, api, context, { tool: "board_start", summary: `start card ${a.card}`, args: a, subject: a.card });
        if (denied) return denied;
        const r = await unwrap(await cluster.POST("/v1/threads/{id}/board/cards/{card}/start", { params: path(info, a.card), signal: context.abortSignal }));
        return changed("started", r);
      }),
    }),
    defineTool({
      name: "board_message",
      description:
        "Send a message to a card's thread: queued after its current work, or with interrupt, cutting in. Not this " +
        "thread, its parent or its sub-agents.",
      parameters: obj({ card: str({ description: "the card's ID" }), message: str({ minLength: 1 }), interrupt: opt(bool()) }),
      execute: run(async (a, info, cluster, api, context) => {
        const denied = await gate(deps, info, api, context, {
          tool: "board_message",
          summary: `message card ${a.card}: ${a.message.slice(0, 200)}`,
          args: a,
          subject: a.card,
        });
        if (denied) return denied;
        const c = await unwrap(
          await cluster.POST("/v1/threads/{id}/board/cards/{card}/message", {
            params: path(info, a.card),
            body: { message: a.message, interrupt: a.interrupt ?? false },
            signal: context.abortSignal,
          }),
        );
        return text(`sent to "${c.title}"${a.interrupt ? ", interrupting it" : ", after its current work"}`);
      }),
    }),
    defineTool({
      name: "board_stop",
      description: "Stop a card's thread, as its Stop button does. Its card stays in its column. Not this thread, its parent or its sub-agents.",
      parameters: obj({ card: str({ description: "the card's ID" }) }),
      execute: run(async (a, info, cluster, api, context) => {
        const denied = await gate(deps, info, api, context, { tool: "board_stop", summary: `stop card ${a.card}`, args: a, subject: a.card });
        if (denied) return denied;
        const c = await unwrap(await cluster.POST("/v1/threads/{id}/board/cards/{card}/stop", { params: path(info, a.card), signal: context.abortSignal }));
        return text(`stopped "${c.title}"`);
      }),
    }),
    defineTool({
      name: "board_read",
      description: "Read a card's thread: its latest answer and its last messages.",
      parameters: obj({ card: str({ description: "the card's ID" }), last: opt(int({ minimum: 1, maximum: 50, description: "how many messages (default 5)" })) }),
      replay: "safe",
      execute: run(async (a, info, cluster, _api, context) => {
        const r = await unwrap(
          await cluster.GET("/v1/threads/{id}/board/cards/{card}/read", {
            params: { ...path(info, a.card), query: a.last !== undefined ? { last: a.last } : {} },
            signal: context.abortSignal,
          }),
        );
        if (!r.card.thread) return text(`"${r.card.title}" is a draft: it has no thread yet.\n\n${r.card.description}`);
        const messages = r.messages.map((m) => `[${m.role}] ${m.text}`).join("\n\n");
        return text(`${cardLine(r.card).slice(2)}\n\n${messages || "(no messages yet)"}`);
      }),
    }),
    defineTool({
      name: "board_depend",
      description:
        "Make a card wait for another card of the project's (on any board), or with remove stop it waiting. A card " +
        "waiting for one that isn't in its board's last column can't start or leave its column, and its column's step " +
        "runs once they're all done.",
      parameters: obj({ card: str({ description: "the card's ID" }), on: str({ description: "the ID of the card it waits for" }), remove: opt(bool()) }),
      execute: run(async (a, info, cluster, _api, context) => {
        const c = await unwrap(
          await cluster.POST("/v1/threads/{id}/board/cards/{card}/depend", {
            params: path(info, a.card),
            body: { on: a.on, remove: a.remove ?? false },
            signal: context.abortSignal,
          }),
        );
        return text(`${a.remove ? "no longer waits" : "waits"}: ${cardLine(c).slice(2)}`);
      }),
    }),
    defineTool({
      name: "board_step_done",
      description:
        "Say you've finished the step of the column this thread's card is in, with a short summary of what you did: " +
        "the card moves on, or waits for a person. With verdict blocked, say why you can't finish it instead: the card " +
        "stays, marked blocked, and whoever moved it there is told. A gate's reviewer gives its verdict this way: " +
        "approve, or request_changes with what must change as the summary.",
      parameters: obj({
        summary: str({ maxLength: 4096 }),
        verdict: opt(oneOf(["done", "blocked", "approve", "request_changes"] as const)),
      }),
      execute: run(async (a, info, cluster, _api, context) => {
        const r = await unwrap(
          await cluster.POST("/v1/threads/{id}/board/step-done", {
            params: { path: { id: info.thread } },
            body: { summary: a.summary, verdict: a.verdict ?? "done" },
            signal: context.abortSignal,
          }),
        );
        const what = { done: "marked done", blocked: "marked blocked", approve: "approved", request_changes: "asked for changes on" }[a.verdict ?? "done"];
        return text(r.cards.map((c) => `${what}: "${c.title}"`).join("\n"));
      }),
    }),
  ];
  const prompt = section(
    "anastro-boards",
    (input) => {
      const project = deps.thread(input.conversationId)?.project;
      return project === undefined ? undefined : boardsPrompt(state(project));
    },
    { tag: false },
  );
  return defineExtension({ name: "anastro-boards", tools: tools as never, sections: [prompt] });
}

